"use strict";
// Trill web UI. Uses the same JSON-RPC API as Squeezebox apps, plus
// /api/* for household settings. Hash routes: #/home, #/music/<tab>,
// #/album/<id>, #/artist/<id>, #/books[/<author>], #/book/<id>, #/radio,
// #/now, #/settings/<tab>, #/settings/devices/<id>, #/search/<term>,
// #/classical[/<tab>], #/composer/<id>, #/work/<id>.

const mobile = window.TrillAndroid;
const webFetch = (...args) => mobile ? mobile.request(...args) : fetch(...args);

const $ = (s, el = document) => el.querySelector(s);
// Links from guides, plugins and metadata are other people's text: a
// `javascript:` address would run as the signed-in user when clicked.
const URL_ATTRS = new Set(["href", "src", "action", "formaction", "xlink:href"]);
const scriptUrl = (v) => /^(javascript|vbscript):/i.test(String(v).replace(/[\u0000-\u0020\u007f]/g, ""));
const h = (tag, attrs = {}, ...kids) => {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs || {})) {
    if (v == null || v === false) continue;
    if (URL_ATTRS.has(k) && scriptUrl(v)) continue;
    if (k.startsWith("on")) el.addEventListener(k.slice(2), v);
    else if (k === "class") el.className = v;
    else el.setAttribute(k, v === true ? "" : v);
  }
  for (const k of kids.flat(Infinity)) if (k != null && k !== false) el.append(k.nodeType ? k : document.createTextNode(k));
  return el;
};
const fmt = (s) => { s = Math.max(0, Math.floor(s || 0)); const hh = Math.floor(s / 3600), m = Math.floor((s % 3600) / 60), x = String(s % 60).padStart(2, "0"); return hh ? `${hh}:${String(m).padStart(2, "0")}:${x}` : `${m}:${x}`; };
const fmtMs = (ms) => fmt((ms || 0) / 1000);
const store = { get(k) { try { return localStorage.getItem(k); } catch { return null; } }, set(k, v) { try { localStorage.setItem(k, v); } catch {} } };
// PHONE and LANDSCAPE, as in app.css. A phone on its side is neither a phone
// held upright nor a desktop: its player is a column on the right.
const phoneLayout = matchMedia("(max-width: 559.98px), (max-width: 860px) and (min-height: 500.02px)");
const landscapeLayout = matchMedia("(min-width: 560px) and (max-width: 1100px) and (max-height: 500px)");
const landscape = () => landscapeLayout.matches;
const phone = () => phoneLayout.matches;
// Browsers keep covers a while, so their addresses change when any cover does.
const coverBust = () => (S.coverBust ? `?v=${S.coverBust}` : "");
const cover = (id, size = 300) => (id != null ? `/music/${id}/cover_${size}x${size}_m.jpg${coverBust()}` : "/imageproxy/none");
function coversChanged(version) {
  if (!version || String(version) === String(S.coverBust)) return;
  S.coverBust = version; store.set("covers", version);
  const renew = (s) => s.replace(/(\/music\/\d+\/cover_[^\s?]+)(\?v=\d+)?/g, `$1?v=${version}`);
  for (const img of document.querySelectorAll('img[src^="/music/"]')) {
    if (img.srcset) img.srcset = renew(img.srcset);
    img.src = renew(img.getAttribute("src"));
  }
}
// Tile artwork at 1x and 2x, so HiDPI screens get a sharp cover. Only two sizes
// per tile keep the server's resized-cover cache small.
const coverSrcset = (id, base = 300) => (id != null ? `${cover(id, base)} ${base}w, ${cover(id, base * 2)} ${base * 2}w` : null);
const TILE_SIZES = "auto, (max-width: 600px) 45vw, 260px";
// Artwork for a queue item: library cover, or the radio programme/song image.
// With nothing playing, the pale wren stands in for the cover.
const NOTHING_PLAYING = "/ui/trill-nothing-playing.svg";
const artOf = (it, size) => !it ? NOTHING_PLAYING : it.artwork_url
  ? (it.url?.startsWith("plugin:bbc:") ? programmeArt(it.artwork_url, size) : it.artwork_url)
  : (Number(it.id) >= 0 ? cover(it.id, size) : "/imageproxy/none");
const enc = encodeURIComponent;

const S = { players: [], known: new Map(), pid: new URLSearchParams(location.search).get("player") || store.get("player"), status: null, providers: [], pin: null, seeking: false, volDrag: false, admin: false, coverBust: store.get("covers"), lyrics: { id: null, data: null } };

async function rpc(player, cmd, { signal } = {}) {
  const headers = { "content-type": "application/json" };
  const r = await webFetch("/jsonrpc.js", { method: "POST", headers, signal, body: JSON.stringify({ id: 1, method: "slim.request", params: [player || "", cmd] }) });
  const j = await r.json();
  if (j.error) throw new Error(j.error);
  return j.result || {};
}
async function api(method, path, body) {
  const headers = { "content-type": "application/json" };
  let r = await webFetch(path, { method, headers, body: body ? JSON.stringify(body) : undefined });
  if (r.status === 403) {
    const j = await r.json().catch(() => ({}));
    throw new Error(j.error || "Only an admin can do that");
  }
  return r.json();
}
const until = (ts) => {
  const d = new Date(ts * 1000), now = new Date();
  const t = d.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
  const tomorrow = new Date(now); tomorrow.setDate(now.getDate() + 1);
  return d.toDateString() === now.toDateString() ? t : d.toDateString() === tomorrow.toDateString() ? `${t} tomorrow` : `${t} ${d.toLocaleDateString([], { weekday: "long" })}`;
};
const mins = (s) => (s < 60 ? "under a minute" : s < 3600 ? `${Math.round(s / 60)} min` : `${Math.floor(s / 3600)} h ${Math.round((s % 3600) / 60)} min`);
const ago = (t) => { const s = Date.now() / 1000 - t; return s < 90 ? "just now" : s < 3600 ? `${Math.round(s / 60)} min ago` : s < 86400 ? `${Math.round(s / 3600)} h ago` : new Date(t * 1000).toLocaleDateString([], { weekday: "short", day: "numeric", month: "short" }); };
const addedThisYear = new Intl.DateTimeFormat([], { day: "numeric", month: "short" });
const addedEarlier = new Intl.DateTimeFormat([], { month: "short", year: "numeric" });
function addedDate(seconds) {
  if (!seconds) return "";
  const date = new Date(seconds * 1000), today = new Date();
  const days = Math.round((today.setHours(0, 0, 0, 0) - date.setHours(0, 0, 0, 0)) / 86400000);
  if (days === 0) return "Today";
  if (days === 1) return "Yesterday";
  if (days > 1 && days < 7) return `${days} days ago`;
  return (today.getFullYear() === date.getFullYear() ? addedThisYear : addedEarlier).format(date);
}
const toastBox = $("#toast");
// Browsers from before popovers (Chrome and Android WebView up to 113) get a
// stand-in, with a class where others have :popover-open. app.css has its half.
if (!HTMLElement.prototype.showPopover) {
  const OPEN = "popover-open", proto = HTMLElement.prototype;
  const known = (selector) => String(selector).replaceAll(`:${OPEN}`, `.${OPEN}`);
  for (const [type, names] of [[Element, ["matches", "querySelector", "querySelectorAll"]], [Document, ["querySelector", "querySelectorAll"]]]) {
    for (const name of names) {
      const native = type.prototype[name];
      type.prototype[name] = function (selector) { return native.call(this, known(selector)); };
    }
  }
  const auto = (except) => [...document.querySelectorAll(`.${OPEN}:not([popover=manual])`)].filter((p) => !except || !p.contains(except));
  const tell = (popup, name, newState) => popup.dispatchEvent(Object.assign(new Event(name), { newState }));
  proto.showPopover = function ({ source } = {}) {
    if (this.classList.contains(OPEN)) return;
    if (this.getAttribute("popover") !== "manual") for (const p of auto(this)) p.hidePopover();
    tell(this, "beforetoggle", "open");
    this.popoverSource = source;
    // There's no top layer to lift it to, so take it out of anything that clips it.
    const layer = this.closest("dialog") || document.body;
    this.popoverHome = this.parentNode === layer ? null : this.parentNode;
    if (this.popoverHome) layer.append(this);
    this.classList.add(OPEN);
    tell(this, "toggle", "open");
  };
  proto.hidePopover = function () {
    if (!this.classList.contains(OPEN)) return;
    tell(this, "beforetoggle", "closed");
    this.classList.remove(OPEN);
    if (this.popoverHome) this.popoverHome.append(this);
    tell(this, "toggle", "closed");
  };
  proto.togglePopover = function (options) {
    this.classList.contains(OPEN) ? this.hidePopover() : this.showPopover(options);
  };
  document.addEventListener("click", (event) => {
    const button = event.target.closest("[popovertarget]");
    for (const p of auto(event.target)) if (!p.popoverSource?.contains(event.target)) p.hidePopover();
    if (button) document.getElementById(button.getAttribute("popovertarget"))?.togglePopover({ source: button });
  }, true);
  document.addEventListener("keydown", (event) => {
    if (event.key === "Escape") for (const p of auto()) p.hidePopover();
  });
}

let toastTimer;
function raiseToast() {
  const modals = document.querySelectorAll("dialog:modal");
  const host = modals[modals.length - 1] || document.body;
  if (toastBox.matches(":popover-open")) toastBox.hidePopover();
  if (toastBox.parentNode !== host) host.append(toastBox);
  toastBox.showPopover();
}
// Every toast goes, whatever else happens: after its time, on a swipe, or
// when its button is used. Hiding can't fail halfway and leave it showing.
function hideToast() {
  clearTimeout(toastTimer);
  toastTimer = null;
  try { if (toastBox.matches(":popover-open")) toastBox.hidePopover(); } catch {}
  toastBox.style.transform = toastBox.style.opacity = "";
  document.body.append(toastBox);
}
function toast(msg, err, ms = 3200) {
  clearTimeout(toastTimer);
  toastTimer = setTimeout(hideToast, ms);
  toastBox.className = err ? "toast err" : "toast";
  toastBox.textContent = msg;
  try { raiseToast(); } catch { hideToast(); }
}
/** A toast with a button on it: what went wrong, and what to do about it. */
function actToast(msg, label, run, err, ms = 9000) {
  toast(msg, err, ms);
  toastBox.classList.add("act");
  toastBox.append(h("button", { type: "button", onclick: () => { hideToast(); run(); } }, label));
}
// Swipe a toast away (sideways or down).
{
  let start = null;
  toastBox.addEventListener("pointerdown", (e) => {
    if (e.target.closest("button")) return;
    start = { x: e.clientX, y: e.clientY };
    toastBox.setPointerCapture(e.pointerId);
  });
  toastBox.addEventListener("pointermove", (e) => {
    if (!start) return;
    const dx = e.clientX - start.x, dy = Math.max(0, e.clientY - start.y);
    toastBox.style.transform = `translate(calc(-50% + ${dx}px), ${dy}px)`;
    toastBox.style.opacity = String(Math.max(0.2, 1 - Math.max(Math.abs(dx), dy) / 160));
  });
  const end = (e) => {
    if (!start) return;
    const far = Math.abs(e.clientX - start.x) > 50 || e.clientY - start.y > 30;
    start = null;
    if (far) hideToast();
    else toastBox.style.transform = toastBox.style.opacity = "";
  };
  toastBox.addEventListener("pointerup", end);
  toastBox.addEventListener("pointercancel", end);
}
// ---------------------------------------------------------------- dialogs
// Every dialog closes on its backdrop, Escape and Back. Each asks the dialog
// with a cancelable "cancel" event, so one that has to stay open prevents it.
// `data-dirty` (unsaved changes) asks first; `data-busy` ignores the backdrop.
function showDialog(dialog) {
  dialog.entry = history.state; // put back when Back closes it
  dialog.addEventListener("close", () => dialog.remove(), { once: true });
  document.body.append(dialog);
  dialog.showModal();
}
function dismiss(dialog) {
  if (dialog.dispatchEvent(new Event("cancel", { cancelable: true }))) dialog.close();
}
// A yes or no question, in place of the browser's own confirm().
function ask(message, yes) {
  yes ||= /^(Forget|Delete|Remove|Clear|Block|Skip|Restart|Write|Revoke|Change|Restore|Move|Discard|Abandon|File|Re-read)\b/.exec(message)?.[1] || "Carry on";
  return new Promise((resolve) => {
    const dialog = h("dialog", { class: "dlg ask-dlg", role: "alertdialog", "aria-label": message },
      h("form", { method: "dialog" },
        h("div", { class: "dlg-body" }, message.split("\n\n").map((text) => h("p", {}, text))),
        h("div", { class: "dlg-foot" }, h("button", { class: "btn quiet", value: "", autofocus: true }, "Cancel"),
          h("button", { class: "btn", value: "yes" }, yes))));
    dialog.addEventListener("close", () => resolve(dialog.returnValue === "yes"));
    showDialog(dialog);
  });
}
// Close a dialog and finish its work behind it. If that fails, it comes back
// as it was. `work` gets a function that says if the same page is still open.
async function inBackground(dialog, saving, work) {
  const { dirty } = dialog.dataset, page = location.hash;
  delete dialog.dataset.dirty;
  dialog.close();
  toast(saving, false, 120_000);
  try { await work(() => location.hash === page); }
  catch (e) {
    if (dirty) dialog.dataset.dirty = dirty;
    showDialog(dialog);
    throw e;
  }
}
document.addEventListener("cancel", (e) => {
  const dialog = e.target;
  if (!(dialog instanceof HTMLDialogElement) || !dialog.dataset.dirty) return;
  e.preventDefault();
  e.stopPropagation();
  ask("Close without saving your changes?", "Close").then((yes) => {
    if (!yes) return;
    delete dialog.dataset.dirty;
    dialog.close();
  });
}, true);
{
  // The press has to begin outside too: selecting text can end there.
  let pressed = null;
  const outside = (e) => {
    if (!(e.target instanceof HTMLDialogElement) || e.target.dataset.busy) return false;
    const { left, right, top, bottom } = e.target.getBoundingClientRect();
    return e.clientX < left || e.clientX >= right || e.clientY < top || e.clientY >= bottom;
  };
  document.addEventListener("pointerdown", (e) => {
    // With a menu open, the press only closes the menu.
    pressed = outside(e) && !document.querySelector(":popover-open:not(#toast)") ? e.target : null;
  }, true);
  document.addEventListener("click", (e) => { if (pressed === e.target && outside(e)) dismiss(pressed); });
}
const restoreQueue = (player, saved) => act(async () => {
  const guard = await playbackGuard(player, [], { canKeep: false, restore: true });
  if (!guard) return;
  await rpc(player, ["queuehistory", "restore", ...guard, `id:${saved.id}`, ...(saved.playing ? ["play:1"] : [])]);
  toast("Earlier queue restored");
  await refreshStatus();
})();
document.addEventListener("toggle", (e) => {
  if (toastTimer && e.target instanceof HTMLDialogElement && e.newState === "open") raiseToast();
}, true);
document.addEventListener("close", (e) => {
  if (toastTimer && e.target === toastBox.parentNode) raiseToast();
}, true);
const act = (fn) => async (...a) => { try { await fn(...a); } catch (e) { toast(e.message, true); } };
// Commands are fire-and-forget: the server pushes the new state back over
// /events. Without that connection, fetch it directly.
const cmd = (c) => act(async () => {
  const player = S.pid;
  if (c[0] === "play") await mobile?.streamTo(player);
  await rpc(player, c);
  if (!S.live) await refreshStatus();
})();
function replaceQueueDialog(count, player, restore) {
  hideToast();
  return new Promise(resolve => {
    const dialog = h("dialog", { class: "dlg", "aria-labelledby": "replace-title" },
      h("form", { method: "dialog" },
        h("div", { class: "dlg-head" }, h("h2", { id: "replace-title" }, "Replace queue?")),
        h("div", { class: "dlg-body" }, `${restore ? "Restoring" : "Playing"} this will clear ${count} queued ${count === 1 ? "track" : "tracks"} on ${player}.`),
        h("div", { class: "dlg-foot" },
          h("button", { class: "btn quiet", value: "cancel", autofocus: true }, "Cancel"),
          h("button", { class: "btn", value: "replace" }, restore ? "Restore and Replace" : "Play and Replace"))));
    dialog.addEventListener("close", () => { dialog.remove(); resolve(dialog.returnValue === "replace"); });
    showDialog(dialog);
  });
}

// Check the selected destination just before a load. The actor checks this
// revision again when committing the command, even after a long-open dialog.
async function playbackGuard(player, params = [], { canKeep = true, restore = false } = {}) {
  if (!player || player !== S.pid) throw new Error("Choose a player first");
  if (mobile?.isPhone(player) && !S.players.some(p => p.playerid === player && p.connected !== 0)) await mobile.streamTo(player);
  const st = await rpc(player, ["status", "-", 1]);
  if (player !== S.pid) return null;
  if (!st.queue_revision) throw new Error("This player is unavailable");
  const source = params.find(p => /^(album|playlist)_id:/.test(p))?.replace("_id:", ":");
  const seek = params.some(p => /^(play_index|from_ms|restart):/.test(p));
  const sameBook = seek && st.audiobook && source === `album:${st.audiobook.album_id}`;
  const reuse = source && source === st.queue_key && params.some(p => p.startsWith("play_index:"))
    && !st["playlist shuffle"] && !st.queue_pending && !st.queue_finished && !st.keep_queue;
  if (st.queue_manual && !sameBook && !reuse && !(canKeep && st.keep_queue)
      && !await replaceQueueDialog(st.queue_manual, st.player_name || player, restore)) return null;
  if (player !== S.pid) return null;
  await mobile?.streamTo(player);
  return player === S.pid ? [`queue_revision:${st.queue_revision}`, ...(reuse ? ["reuse:1"] : [])] : null;
}

function queueFeedback(player, mode, result) {
  const { count, at, queue_revision } = result;
  const after = S.status?.queue_source ? `Playing after ${S.status.queue_source}` : "Playing after current selection";
  toast(mode === "insert" ? "Playing next" : mode === "after" ? after
    : count > 1 ? `${count} tracks added to queue` : "Added to queue", false, 4500);
  if (queue_revision && count) {
    toastBox.classList.add("act");
    toastBox.append(h("button", { type: "button", onclick: act(async () => {
      hideToast();
      if (player !== S.pid) throw new Error("The selected player changed");
      await rpc(player, ["playlist", "undoadd", at, count, `queue_revision:${queue_revision}`]);
      await refreshStatus();
      toast("Removed from queue");
    }) }, "Undo"));
  }
}

function play(params, mode = "load", msg) {
  return act(async () => {
    const player = S.pid;
    if (!player) throw new Error("Choose a player first");
    const guard = mode === "load" ? await playbackGuard(player, params, { canKeep: !params.includes("book:1") }) : [];
    if (!guard || player !== S.pid) return;
    const playlist = params.find(p => p.startsWith("playlist_id:"));
    const command = playlist ? ["savedplaylists", "play", playlist.slice("playlist_".length)] : ["playlistcontrol"];
    const order = params.includes("order:shuffle") ? [] : ["order:natural"];
    const r = await rpc(player, [...command, `cmd:${mode}`, ...params.filter(p => p !== playlist), ...order, ...guard]);
    if (mode !== "load") queueFeedback(player, mode, r);
    else toast(r.message || (r.kept ? "Queue protected: added to the end" : msg || (r.resumed_at ? `Resuming from ${r.resumed_at}` : "Playing")));
    await refreshStatus();
  })();
}
// replaceChildren, but skipping empty values (which it would print as "null").
const fill = (el, ...kids) => el.replaceChildren(...kids.flat(Infinity).filter((k) => k != null && k !== false));
// The "explicit" mark: a small E badge, with the word for screen readers.
const explicitMark = () => h("abbr", { class: "e-badge", title: "Explicit", "aria-label": "Explicit" }, "E");
// An album's mark. A compilation with only a few explicit songs gets an
// outlined mark that says how many, rather than branding the whole album.
const someExplicit = (a) => a.explicit && a.compilation == 1 && a.tracks && a.explicit_songs * 2 <= a.tracks;
function albumExplicitMark(a) {
  if (!a.explicit) return null;
  if (!someExplicit(a)) return explicitMark();
  const label = `${a.explicit_songs} of ${a.tracks} songs explicit`;
  return h("abbr", { class: "e-badge some", title: label, "aria-label": label }, "E");
}
// Long text (show descriptions): a few lines, with "More" to expand.
const clampText = (text, extra) => {
  const p = h("p", { class: "desc clamped" }, text);
  const tail = extra ? h("span", { class: "desc-extra", hidden: true }, extra) : null;
  const more = h("button", { class: "linkish", onclick: () => { const c = p.classList.toggle("clamped"); more.textContent = c ? "More" : "Less"; if (tail) tail.hidden = c; } }, "More");
  // "More" only when the text is cut short (or there's a link to reveal).
  if (!tail) {
    more.hidden = true;
    new ResizeObserver(() => { if (p.classList.contains("clamped")) more.hidden = p.scrollHeight <= p.clientHeight + 1; }).observe(p);
  }
  return h("div", { class: "desc-wrap" }, p, more, tail);
};
// A show's description: in full unless it's long.
const showDescription = (text) => text.length > 700 ? clampText(text) : h("p", { class: "desc" }, text);
const empty = (title, text) => h("div", { class: "empty" }, h("strong", {}, title), text);

// ---------------------------------------------------------------- players
let pstate = {};
let waitingForPlayer = false;
function setPickerStates(states) {
  const now = performance.now();
  const deadline = (seconds) => seconds == null ? null : now + seconds * 1000;
  pstate = Object.fromEntries(Object.entries(states || {}).map(([id, state]) => [
    id, { ...state, sleepUntil: deadline(state.sleep_in), bedtimeUntil: deadline(state.bedtime_in) },
  ]));
}
// Bedtime mode: while a bedtime story runs on the chosen player, Trill is
// only Now Playing, always dark and without navigation, until someone exits
// or morning comes. It outlasts the story, so the screen doesn't turn bright
// on a sleeper, and a reload.
// It never comes on between 6am and noon, whatever is playing.
const isMorning = () => { const hour = new Date().getHours(); return hour >= 6 && hour < 12; };
// The first 6am after bedtime mode came on.
function bedtimeMorning(since) {
  const at = new Date(since);
  if (at.getHours() >= 6) at.setDate(at.getDate() + 1);
  return at.setHours(6, 0, 0, 0);
}
const bedtimeSaved = () => { try { return JSON.parse(store.get("bedtime_mode")) || {}; } catch { return {}; } };
const bedtimeMode = { on: false, ends: 0, since: 0, from: null };
{
  const { player, ends, since, left } = bedtimeSaved();
  if (!left && player && player === S.pid && Date.now() < bedtimeMorning(since)) Object.assign(bedtimeMode, { on: true, ends, since });
}
const saveBedtime = (left) => store.set("bedtime_mode", JSON.stringify({ player: S.pid, ends: bedtimeMode.ends, since: bedtimeMode.since, left }));
// When the chosen player's story ends, by this device's clock.
function bedtimeEnds() {
  const until = pstate[S.pid]?.bedtimeUntil;
  return until == null || mobile?.local ? null : Date.now() + until - performance.now();
}
function followBedtime() {
  const ends = bedtimeEnds();
  if (ends != null && isMorning()) {
    // Stay out of this story after noon too.
    bedtimeMode.ends = ends;
    saveBedtime(true);
  } else if (ends != null && bedtimeMode.on) {
    if (Math.abs(bedtimeMode.ends - ends) > 5000) { Object.assign(bedtimeMode, { ends, since: Date.now() }); saveBedtime(false); }
  } else if (ends != null) {
    // Having exited, stay out until this player starts or extends a story.
    const last = bedtimeSaved();
    if (!last.left || last.player !== S.pid || Math.abs(last.ends - ends) > 60_000) whenIdle("bedtime", enterBedtime);
  }
  paintBedtime();
}
function enterBedtime() {
  const ends = bedtimeEnds();
  if (bedtimeMode.on || ends == null || isMorning()) return;
  Object.assign(bedtimeMode, { on: true, ends, since: Date.now(), from: location.hash || "#/music" });
  saveBedtime(false);
  showBedtime();
  if (location.hash === "#/now") route();
  else location.hash = "#/now";
}
function exitBedtime() {
  const { from } = bedtimeMode;
  Object.assign(bedtimeMode, { on: false, from: null });
  saveBedtime(true);
  showBedtime();
  if (from && from !== location.hash) location.hash = from;
  else route();
}
function showBedtime() {
  const { on } = bedtimeMode;
  document.documentElement.toggleAttribute("data-bedtime", on);
  applyTheme();
  $(".bedtime-bar")?.remove();
  if (on) {
    $(".app").prepend(h("header", { class: "bedtime-bar" }, svgIcon("bed"),
      h("div", { class: "bedtime-copy" }, h("b", {}, "Bedtime"), h("small", {})),
      h("button", { type: "button", class: "btn", "aria-label": "Exit bedtime mode", onclick: exitBedtime }, "Exit")));
    paintBedtime();
  }
  syncQueue();
}
function paintBedtime() {
  if (!bedtimeMode.on) return; // (looking for the bar searches the whole page)
  if (Date.now() >= bedtimeMorning(bedtimeMode.since)) { exitBedtime(); return; }
  const label = $(".bedtime-bar small");
  if (!label) return;
  const ends = bedtimeEnds(), minutes = Math.max(1, Math.ceil((ends - Date.now()) / 60_000));
  const when = ends != null ? `Switches off in ${minutes < 60 ? `${minutes} min` : `${Math.floor(minutes / 60)} h ${minutes % 60} min`}`
    : waitingForPlayer ? "Reconnecting" : S.players.length ? "Story finished" : "";
  const text = [S.pid ? playerName(S.pid) : "", when].filter(Boolean).join(" · ");
  if (label.textContent !== text) label.textContent = text;
}
const playerName = (id) => mobile?.isPhone(id) ? "This phone" : S.players.find((p) => p.playerid === id)?.name
  || S.known.get(id)?.name || (id === store.get("player") ? store.get("player_name") : null) || id;
// Players come and go (S.players are the connected ones). S.known keeps what
// the others are called, for anything that mentions them.
async function rememberPlayers() {
  const { players = [] } = await api("GET", "/api/players/remembered").catch(() => ({}));
  for (const p of players) S.known.set(p.playerid, p);
  return players;
}
function receivePlayers(players, states, local) {
  S.players = players || [];
  for (const { playerid, name, model, modelname } of S.players) S.known.set(playerid, { playerid, name, model, modelname, connected: 0 });
  S.localPlayer = local;
  setPickerStates(states);
  const before = S.pid;
  if (!S.pid) {
    S.pid = mobile?.phoneId || S.players[0]?.playerid || null;
    if (S.pid) store.set("player", S.pid);
  }
  const linked = S.pid && S.players.find((p) => p.cast_device === S.pid);
  if (linked) {
    S.pid = linked.playerid;
    store.set("player", S.pid);
    S.status = null;
  }
  const selected = S.players.find((p) => p.playerid === S.pid);
  if (selected && S.pid === store.get("player") && selected.name !== store.get("player_name")) {
    store.set("player_name", selected.name);
  }
  const wasWaiting = waitingForPlayer;
  waitingForPlayer = !!S.pid && !mobile?.isPhone(S.pid) && S.pid !== WP.player && !selected;
  for (const node of document.querySelectorAll("[data-room-network]")) {
    const player = S.players.find((p) => p.playerid === node.dataset.roomNetwork);
    node.textContent = roomNetworkText(player?.network, player?.battery);
    node.hidden = !node.textContent;
  }
  renderChip();
  if (wasWaiting && !waitingForPlayer) refreshStatus();
  if (!wasWaiting && waitingForPlayer) S.bookPage?.();
  if (wasWaiting !== waitingForPlayer) S.refreshListening?.();
  followBedtime();
  return before !== S.pid;
}
let playersInFlight = null;
function refreshPlayers() {
  playersInFlight ??= refreshPlayersNow().finally(() => (playersInFlight = null));
  return playersInFlight;
}
async function refreshPlayersNow() {
  try {
    const r = await rpc("", ["serverstatus", 0, 100, "local_player:1", "picker:1"]);
    if (receivePlayers(r.players_loop, r.picker_states, r.local_player) && events) connectEvents();
  } catch {
    if (S.pid && !mobile?.isPhone(S.pid) && S.pid !== WP.player && !waitingForPlayer) {
      waitingForPlayer = true;
      S.refreshListening?.();
    }
    renderChip();
  }
}
function groupLabel(st) {
  if (!st?.sync_master) return playerName(S.pid);
  const ids = [st.sync_master, ...(st.sync_slaves || "").split(",")].filter(Boolean);
  return ids.map(playerName).join(" + ");
}
const pickerOpen = () => $("#picker").open;
function closePicker() {
  $("#picker").close();
}
// How the audio reaches a player: straight from the file, or worked on by
// the server first (and why).
function streamText(sr, name = "the player") {
  if (!sr?.how) return "";
  const why = sr.why ? ` because ${sr.why}` : "";
  return { direct: `Sent to ${name} as it is`, internet: `${name} fetches it from the internet itself`,
    decoded: `Decoded by the server${why}`, converted: `Converted by the server${why}` }[sr.how] || "";
}
const streamPip = (sr, mode) => sr?.how && mode !== "stop"
  ? h("i", { class: `pip ${sr.how === "direct" || sr.how === "internet" ? "as-is" : "worked"}`, title: streamText(sr), "aria-label": streamText(sr) }) : null;
function renderChip() {
  const name = mobile?.local ? "This phone" : S.pid ? (waitingForPlayer ? playerName(S.pid) : groupLabel(S.status)) : "No players yet";
  $("#chip-name").textContent = waitingForPlayer && !mobile?.local ? `${name} · Reconnecting` : name;
  $("#player-chip").setAttribute("aria-label", S.pid || mobile?.local ? `Choose a player. Playing on ${name}` : "Choose a player");
  $("#player-chip .dot .pip")?.remove();
  const pip = streamPip(S.status?.stream, S.status?.mode);
  if (pip) $("#player-chip .dot").append(pip);
  if (pickerOpen()) renderPicker();
  renderDjButton();
}
function choosePlayer(id) {
  if (mobile?.local && !mobile.isPhone(id)) mobile.control("stop").catch((e) => toast(e.message, true));
  const name = playerName(id);
  S.pid = id; store.set("player", id); store.set("player_name", name); waitingForPlayer = false;
  S.lyrics = { id: null, data: null };
  S.status = null; S.seeking = false; S.volDrag = false; renderBar();
  closePicker();
  connectEvents();
  refreshStatus().then(route);
  followBedtime();
}
// ---------------------------------------------------------------- this browser as a player
// "Play in this browser": the server makes this browser a player and
// streams its queue as one MP3 stream. Only the tab that asked plays; if
// another tab asks, this one lets go.
const randomId = () => (crypto.randomUUID?.() || Array.from({ length: 4 }, () => Math.random().toString(36).slice(2, 10)).join("-"));
const WP = { player: null, token: null, stream: null, es: null, audio: null, tab: randomId() };
function browserLabel() {
  const ua = navigator.userAgent;
  const b = /Edg\//.test(ua) ? "Edge" : /Firefox\//.test(ua) ? "Firefox" : /Chrome\//.test(ua) ? "Chrome" : /Safari\//.test(ua) ? "Safari" : "browser";
  const os = /iPhone|iPad/.test(ua) ? "iPhone" : /Android/.test(ua) ? "Android" : /Mac OS/.test(ua) ? "Mac" : /Windows/.test(ua) ? "Windows" : /Linux/.test(ua) ? "Linux" : "";
  return os ? `${b} on ${os}` : b;
}
function wpAudio() {
  if (WP.audio) return WP.audio;
  const a = new Audio();
  a.preload = "none";
  const reconnect = () => {
    const source = a.getAttribute("src");
    if (!WP.stream || !source?.startsWith(WP.stream)) return;
    // An interrupted HTTP response can finish cleanly in the browser.
    setTimeout(() => {
      if (S.pid === WP.player && S.status?.mode === "play" && a.getAttribute("src") === source) wpConnect();
    }, 1000);
  };
  a.addEventListener("error", reconnect);
  a.addEventListener("ended", reconnect);
  // Tell the server when sound really starts or stalls, so the position
  // (lyrics, progress, book places) matches what is heard.
  const report = (playing) => {
    if (!WP.player || !a.getAttribute("src") || a.src.startsWith("data:")) return;
    webFetch(`/api/webplayer/${enc(WP.player)}/state?k=${enc(WP.token)}`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ tab: WP.tab, playing }) }).catch(() => {});
  };
  a.addEventListener("playing", () => report(true));
  // "stalled" is about fetching data. Audio can still be playing from its
  // buffer, and freezing the server clock then prevents it from sending more.
  for (const ev of ["waiting", "pause", "emptied", "ended"]) a.addEventListener(ev, () => report(false));
  WP.audio = a;
  return a;
}
function wpConnect() {
  const a = wpAudio();
  a.src = `${WP.stream}&r=${Date.now()}`;
  a.play().catch((e) => {
    if (e.name !== "NotAllowedError") return;
    toast("Tap anywhere to start the sound");
    document.addEventListener("pointerdown", () => a.play().catch(() => {}), { once: true });
  });
}
function wpLetGo(msg) {
  WP.es?.close(); WP.es = null;
  if (WP.audio) { WP.audio.pause(); WP.audio.removeAttribute("src"); WP.audio.load(); }
  WP.player = null; WP.token = null; WP.stream = null;
  try { sessionStorage.removeItem("playhere"); } catch {}
  if (msg) toast(msg);
  if (pickerOpen()) renderPicker();
}
async function playHere(auto, select = true) {
  // Unlock audio while we still have the click (Safari needs this).
  if (!auto) { const a = wpAudio(); a.src = "data:audio/wav;base64,UklGRiQAAABXQVZFZm10IBAAAAABAAEAQB8AAEAfAAABAAgAZGF0YQAAAAA="; a.play().catch(() => {}); }
  let device = store.get("device");
  if (!device) { device = randomId(); store.set("device", device); }
  const r = await api("POST", "/api/webplayer/claim", { device, tab: WP.tab, name: browserLabel() });
  if (r.error) throw new Error(r.error);
  WP.player = r.player; WP.token = r.token; WP.stream = r.stream;
  try { sessionStorage.setItem("playhere", "1"); } catch {}
  wpAudio().volume = r.volume ?? 1;
  WP.es?.close();
  const es = new EventSource(`/api/webplayer/${enc(r.player)}/control?k=${enc(r.token)}`);
  WP.es = es;
  es.onmessage = (e) => {
    if (WP.es !== es) return;
    const m = JSON.parse(e.data), a = wpAudio();
    switch (m.op) {
      case "hello": if (m.tab && m.tab !== WP.tab) wpLetGo("Playing in another tab now"); else if (m.volume != null) a.volume = m.volume; break;
      case "claimed": if (m.tab !== WP.tab) wpLetGo(m.tab ? "Playing in another tab now" : null); break;
      case "start": wpConnect(); break;
      case "stop": a.pause(); a.removeAttribute("src"); a.load(); break;
      case "pause": a.pause(); break;
      case "play": if (!a.getAttribute("src") || a.src.startsWith("data:")) wpConnect(); else a.play().catch(() => {}); break;
      case "volume": a.volume = Math.max(0, Math.min(1, m.volume)); break;
    }
  };
  es.onerror = () => {
    // The server restarted: the player is gone, so ask again.
    if (WP.es === es && es.readyState === EventSource.CLOSED) setTimeout(() => WP.player && playHere(true).catch(() => wpLetGo()), 2000);
  };
  // Whatever is already playing there carries on here.
  if (select) {
    wpConnect();
    if (S.pid !== WP.player) choosePlayer(WP.player); else closePicker();
  }
  return r.player;
}
async function stopHere() {
  const id = WP.player;
  wpLetGo();
  if (id) await api("POST", "/api/webplayer/release", { player: id, tab: WP.tab }).catch(() => {});
}
function pickerBadge(icon, label, deadline, showMinutes = false) {
  return h("span", { class: `pick-badge ${icon}`, role: "img", "aria-label": label, title: label,
    "data-deadline": deadline, "data-timer-label": deadline == null ? null : label },
  svgIcon(icon), showMinutes ? h("span", { class: "pick-minutes", "aria-hidden": "true" }) : null);
}
function updatePickerTimers(root) {
  const now = performance.now();
  for (const timer of root.querySelectorAll("[data-deadline]")) {
    const minutes = Math.max(0, Math.ceil((Number(timer.dataset.deadline) - now) / 60_000));
    const value = String(minutes);
    if (timer.dataset.minutes === value) continue;
    timer.dataset.minutes = value;
    const label = `${timer.dataset.timerLabel}, ${value} ${minutes === 1 ? "minute" : "minutes"} left`;
    timer.title = label;
    timer.setAttribute("aria-label", label);
    const text = $(".pick-minutes", timer);
    if (text) text.textContent = `${value}m`;
  }
}
const pickerPowerPending = new Set();
let pickerShowAsleep = false;
let pickerMoving = false;
async function movePlayback(from, name, prepare) {
  if (pickerMoving || S.pid !== from) return;
  const playing = S.status?.mode === "play";
  pickerMoving = true;
  renderPicker();
  try {
    const id = await prepare();
    if (S.pid !== from) return;
    await rpc(from, ["transfer", `to:${id}`]);
    if (id === WP.player && playing && !WP.audio?.getAttribute("src")?.startsWith(WP.stream)) wpConnect();
    toast(`Moved to ${name}`);
    choosePlayer(id);
  } finally {
    pickerMoving = false;
    if (pickerOpen()) renderPicker();
  }
}
let subsonicPlaying = [];
async function refreshSubsonicPlaying() {
  const user = S.me;
  if (!user || user.role === "child" || !pickerOpen()) return;
  const entries = await api("GET", "/api/subsonic/playing").catch(() => []);
  if (pickerOpen() && user === S.me && Array.isArray(entries)) {
    subsonicPlaying = entries;
    renderPicker();
  }
}
// The output protocol is independent of permission to receive casts.
const castProtocols = new Map([["chromecast", "Chromecast"], ["airplay", "AirPlay"], ["ariacast", "AriaCast"]]);
function castProtocol(player) {
  return castProtocols.get(player.model ?? player.modelname?.toLowerCase());
}
function playerOption(player) {
  const protocol = castProtocol(player);
  const name = player.name || player.playerid;
  return protocol ? `${name} (${protocol})` : name;
}
function deviceDescription(player) {
  const protocol = castProtocol(player);
  const model = player.modelname || protocol || player.model || "Unknown player";
  return protocol && protocol !== model ? `${protocol} · ${model}` : model;
}

function renderPicker() {
  const p = $("#picker");
  if (mobile && !mobile.online) return mobile.offlinePicker(p);
  const who = $(".who", p);
  who.hidden = !S.me;
  if (S.me) {
    $(".avatar", who).textContent = S.me.name.slice(0, 1).toUpperCase();
    $("b", who).textContent = S.me.name;
  }
  // The group the selected player is in (it can gather others from here).
  const from = S.pid, st = S.status, group = new Set(st?.sync_master ? [st.sync_master, ...(st.sync_slaves || "").split(",")].filter(Boolean) : []);
  const groupFor = (id) => pstate[id]?.sync_master || (group.has(id) ? st.sync_master : id);
  const ib = (id, icon, label, onclick, pressed) => h("button", { type: "button", class: "pk-ico", title: label,
    "aria-label": label, "aria-pressed": pressed == null ? null : String(pressed), "data-pick-key": `${id}:${icon}`, onclick }, svgIcon(icon));
  const players = [...S.players];
  // This tab is a player as soon as it asks; the list catches up a moment later.
  if (WP.player && !players.some((pl) => pl.playerid === WP.player)) players.unshift({ playerid: WP.player, name: browserLabel(), power: 1, model: "webplayer" });
  if (mobile?.phoneId && !players.some((pl) => mobile.isPhone(pl.playerid))) {
    players.push({ playerid: mobile.phoneId, power: 0, connected: 0 });
  }
  const clusters = new Map();
  for (const pl of players) {
    const master = groupFor(pl.playerid);
    if (!clusters.has(master)) clusters.set(master, []);
    const members = clusters.get(master);
    if (pl.playerid === master) members.unshift(pl); else members.push(pl);
  }
  const currentGroup = groupFor(from);
  // Players at bedtime, or past their bedtime or listening time, sit behind a
  // divider so a stray tap can't wake, join or move them. The one you're
  // already on stays in the open with its group.
  const asleep = (id) => pstate[id]?.bedtimeUntil != null || !!pstate[id]?.time_blocked;
  const currentFirst = players.some((pl) => pl.playerid === from) ? clusters.get(currentGroup) : null;
  currentFirst?.sort((a, b) => Number(b.playerid === from) - Number(a.playerid === from));
  if (currentFirst) clusters.delete(currentGroup);
  const awake = [], sleeping = [];
  for (const members of clusters.values()) (members.some((pl) => asleep(pl.playerid)) ? sleeping : awake).push(members);
  const sleepers = sleeping.flat();
  const counting = sleepers.filter((pl) => pstate[pl.playerid]?.bedtimeUntil != null).length;
  const sleepLabel = `${sleepers.length} ${sleepers.length === 1 ? "player" : "players"} ${
    counting === sleepers.length ? "in bedtime" : counting ? "in or past bedtime" : "past bedtime"}`;
  const row = (pl) => {
    const id = pl.playerid, mine = id === WP.player, cur = id === from;
    const phone = mobile?.isPhone(id), connectPhone = phone && pl.connected === 0;
    const name = mine ? "This browser" : playerName(id);
    const protocol = castProtocol(pl);
    const target = mine ? "this browser" : name;
    const ps = pstate[id] || {};
    const mode = ps.mode || (cur ? st?.mode : null) || (pl.isplaying ? "play" : "stop");
    const state = connectPhone ? pickerBadge("play", "Enable playback on this phone") : !pl.power ? null
      : ["Starting", "Buffering"].includes(pl.playback_state) ? pickerBadge("hourglass", pl.playback_state)
      : mode === "play" ? pickerBadge("play", "Playing")
      : mode === "pause" ? pickerBadge("pause", "Paused") : pickerBadge("idle", "Idle");
    const inGroup = !cur && groupFor(id) === currentGroup;
    const canMove = !cur && !inGroup && !ps.power_blocked && (phone || pl.connected !== 0) && st?.playlist_tracks > 0;
    const canGroup = !cur && !mine && pl.model !== "webplayer" && from !== WP.player && st &&
      (inGroup || !ps.power_blocked && !pstate[from]?.power_blocked);
    const wakePhone = async () => {
      await mobile.streamTo(id);
      if (S.pid === from && !S.players.find((player) => player.playerid === id)?.power) {
        await rpc(id, ["power", "1"]);
        await refreshPlayers();
      }
    };
    const power = ib(id, "power", `Power for ${name}`, act(async () => {
      if (pickerPowerPending.has(id)) return;
      pickerPowerPending.add(id);
      renderPicker();
      try {
        if (connectPhone) await mobile.streamTo(id);
        await rpc(id, ["power", pl.power ? "0" : "1"]);
        await refreshPlayers();
      } finally {
        pickerPowerPending.delete(id);
        if (pickerOpen()) renderPicker();
      }
    }), Boolean(pl.power));
    power.disabled = !pl.power && !!ps.power_blocked;
    power.title = power.disabled ? ps.power_blocked : `Turn ${name} ${pl.power ? "off" : "on"}`;
    if (pickerPowerPending.has(id)) power.setAttribute("aria-disabled", "true");
    const move = canMove ? ib(id, "move", `Move what's playing on ${playerName(from)} to ${target}`, act(() => movePlayback(from, target, async () => {
      if (phone) await wakePhone();
      if (mine && !pl.power) await rpc(id, ["power", "1"]);
      return id;
    }))) : null;
    if (move && pickerMoving) move.setAttribute("aria-disabled", "true");
    return h("div", { class: "pick-row" },
      h("button", { type: "button", class: "pick-main", "aria-current": String(cur), "data-pick-key": `${id}:select`, onclick: act(async () => {
        if (connectPhone) await mobile.streamTo(id);
        if (S.pid === from) choosePlayer(id);
      }) },
        h("span", { class: "pick-label" }, h("b", { title: name }, name),
          protocol ? h("small", {}, protocol) : null),
        h("span", { class: "pick-status" }, state,
          ps.profile ? pickerBadge("shield", `Parental controls, ${ps.profile}`) : null,
          pl.power && ps.sleepUntil != null ? pickerBadge("moon", "Sleep timer", ps.sleepUntil) : null,
          ps.bedtimeUntil != null ? pickerBadge("bed", "Bedtime timer", ps.bedtimeUntil, true) : null)),
      power,
      canGroup ? ib(id, "link", inGroup ? `Take ${name} out of the group` : `Play ${name} together with ${playerName(from)}`, act(async () => {
        if (inGroup) { await rpc(id, ["sync", "-"]); toast(`${name} left the group`); }
        else {
          if (phone) await wakePhone();
          if (S.pid !== from) return;
          await rpc(id, ["sync", from]);
          toast(`${name} now plays with ${playerName(from)}`);
        }
        await refreshStatus(); renderPicker();
      }), inGroup) : null,
      move,
      mine ? ib(id, "stop", "Stop playing in this tab", act(stopHere)) : null);
  };
  const list = $(".picker-players", p);
  const scrollTop = list.scrollTop;
  const focusKey = list.contains(document.activeElement) ? document.activeElement.dataset.pickKey : null;
  const offerBrowser = !mobile && !WP.player && S.localPlayer === false;
  const moveToBrowser = offerBrowser && from && st?.playlist_tracks > 0
    ? ib("browser", "move", `Move what's playing on ${playerName(from)} to this browser`, act(() => movePlayback(from, "this browser", async () => {
      const id = await playHere(false, false);
      if (S.pid === from) await rpc(id, ["power", "1"]);
      return id;
    }))) : null;
  if (moveToBrowser && pickerMoving) moveToBrowser.setAttribute("aria-disabled", "true");
  const cluster = (members) => members.length === 1 ? row(members[0])
    : h("div", { class: "pick-grouped", role: "group", "aria-label": "Synced players" }, members.map(row));
  fill(list,
    ...(currentFirst ? [currentFirst, ...awake] : awake).map(cluster),
    sleepers.length ? h("button", { type: "button", class: "pick-asleep", "aria-expanded": String(pickerShowAsleep),
      "data-pick-key": "asleep", onclick: () => { pickerShowAsleep = !pickerShowAsleep; renderPicker(); } },
    h("span", {}, sleepLabel), svgIcon("chevron")) : null,
    ...(pickerShowAsleep ? sleeping.map(cluster) : []),
    subsonicPlaying.map((item) => h("div", { class: "pick-row subsonic-playing" },
      h("img", { src: `/music/${item.track}/cover_80.jpg${coverBust()}`, width: 40, height: 40, alt: "" }),
      h("div", {}, h("b", {}, `${item.client} · ${item.listener}`),
        h("div", {}, [item.artist, item.title].filter(Boolean).join(" — ")),
        h("small", { class: "muted" }, `OpenSubsonic · ${item.state} · ${fmt(item.position)} / ${fmt(item.duration)} · read only`)))),
    offerBrowser ? h("div", { class: "pick-row" }, h("button", { type: "button", class: "pick-main", "data-pick-key": "browser", onclick: act(() => playHere()) },
      h("b", {}, "This browser"), pickerBadge("play", "Play through this tab's speakers")), moveToBrowser) : null,
    players.length ? null : h("p", { class: "muted", style: "padding:8px 12px" }, "Switch on a Squeezebox or start squeezelite and it appears here."));
  updatePickerTimers(list);
  list.scrollTop = scrollTop;
  if (focusKey) Array.from(list.querySelectorAll("button")).find((b) => b.dataset.pickKey === focusKey)?.focus({ preventScroll: true });
}
$("#picker .who button").addEventListener("click", () => { closePicker(); switchPerson(); });
function openPicker() {
  pickerShowAsleep = false;
  subsonicPlaying = [];
  renderPicker();
  const p = $("#picker");
  p.entry = history.state;
  p.showModal();
  refreshSubsonicPlaying();
  const refresh = setInterval(refreshSubsonicPlaying, 5000);
  p.addEventListener("close", () => clearInterval(refresh), { once: true });
  $(".picker-players").scrollTop = 0;
}
$("#player-chip").addEventListener("click", openPicker);

// ---------------------------------------------------------------- status & bar
const TAGS = "tags:alcdJKeyoTIrEWs";
let statusAt = 0;
// A burst of refresh requests (e.g. timers firing together when a phone
// wakes the page) shares one request instead of sending dozens.
let statusInFlight = null;
const podcastOf = (st) => {
  const item = st?.playlist_loop?.[0];
  return item?.podcast || item?.url?.startsWith("podcast:ep:") ? item : null;
};
function refreshStatus() {
  if (!S.pid) { S.status = null; renderBar(); return Promise.resolve(); }
  // A request for the player we just left isn't an answer for this one.
  const pid = S.pid;
  if (statusInFlight?.pid !== pid) {
    const p = rpc(pid, ["status", "-", 1, TAGS])
      .then((st) => { if (S.pid === pid && (!waitingForPlayer || st.player_connected !== 0)) applyStatus(st); }, () => {})
      .finally(() => { if (statusInFlight === p) statusInFlight = null; });
    p.pid = pid;
    statusInFlight = p;
  }
  return statusInFlight;
}
function applyStatus(st) {
  {
    const was = S.status?.playlist_loop?.[0], now_ = st.playlist_loop?.[0];
    const oldPodcast = podcastOf(S.status), newPodcast = podcastOf(st);
    const modeChanged = S.status?.mode !== st.mode;
    const queueChanged = S.status?.queue_revision !== st.queue_revision || S.status?.playlist_timestamp !== st.playlist_timestamp;
    const changed = !S.status || S.status.playlist_cur_index !== st.playlist_cur_index || was?.id !== now_?.id
      || S.status.queue_key !== st.queue_key
      || S.status?.audiobook?.album_id !== st.audiobook?.album_id
      || was?.album_id !== now_?.album_id || was?.url !== now_?.url || S.status?.player_connected !== st.player_connected
      || oldPodcast?.url !== newPodcast?.url || !!oldPodcast !== !!newPodcast || oldPodcast?.artwork_url !== newPodcast?.artwork_url
      || was?.title !== now_?.title || was?.artist !== now_?.artist;
    if (changed || modeChanged || queueChanged || S.status?.["mixer volume"] !== st["mixer volume"]
      || Math.abs((st.time || 0) - liveTime()) > 2) mobile?.mediaChanged?.();
    // An answer to an earlier step of a drag mustn't move the slider back.
    if (volLatest.has(S.pid)) st["mixer volume"] = volLatest.get(S.pid);
    else if (S.volDrag && S.status) st["mixer volume"] = S.status["mixer volume"];
    S.status = st; statusAt = performance.now();
    // Queue edits refresh the panel without rebuilding the lyrics or chapters.
    if (location.hash.startsWith("#/now") && !mobile?.local) { if (changed) renderNow(); else updateNow(); }
    renderBar(); renderChip(); S.bookPage?.();
    if (changed || queueChanged || modeChanged) S.refreshListening?.();
  }
}

// ---------------------------------------------------------------- live updates
// One Server-Sent Events connection: the selected player's status and every
// player's summary arrive the moment anything changes. The browser
// reconnects by itself if it drops.
let events = null;
function connectEvents() {
  events?.close();
  S.live = false;
  if (mobile && (!mobile.online || document.hidden)) return;
  const es = new EventSource(`/events?tags=${enc(TAGS)}${S.pid ? `&player=${enc(S.pid)}` : ""}`);
  events = es;
  // Connecting again may follow a gap, so what guides say is asked for afresh.
  es.addEventListener("open", () => { S.live = true; if (events === es) refreshAlbumGuides(); });
  es.addEventListener("error", () => {
    if (events !== es) return;
    S.live = false;
    refreshPlayers();
  });
  es.addEventListener("status", (e) => {
    if (events !== es || S.seeking) return;
    const status = JSON.parse(e.data);
    if (!waitingForPlayer || status.player_connected !== 0) applyStatus(status);
  });
  es.addEventListener("plugins", () => {
    if (events !== es) return;
    refreshAlbumGuides();
    refreshPluginNavigation().then(() => {
      if (location.hash.startsWith("#/radio")) route();
    });
  });
  es.addEventListener("activity", (e) => { if (events === es) renderActivity(JSON.parse(e.data)); });
  es.addEventListener("tours", (e) => {
    if (events !== es) return;
    if (JSON.parse(e.data).list) { refreshAlbumGuides(); return; }
    S.tourGen = (S.tourGen || 0) + 1;
    if (view.classList.contains("now")) { S.lyrics.id = null; loadLyrics(S.status?.playlist_loop?.[0]); }
  });
  es.addEventListener("assistant", (e) => {
    if (events !== es) return;
    const d = JSON.parse(e.data);
    if (d.note) loadDjNote(); else askChanged(d.session);
  });
  es.addEventListener("hello", (e) => {
    const { build, covers } = JSON.parse(e.data);
    coversChanged(covers);
    if (S.build && build !== S.build) whenIdle("reload", () => { saveScroll(); location.reload(); });
    S.build = build;
  });
  es.addEventListener("library", (e) => {
    coversChanged(JSON.parse(e.data).covers);
    refreshClassical();
    whenIdle("album-guides", refreshAlbumGuides, 2000);
    const top = (location.hash || "#/music").split("/")[1] || "music";
    if (LIBRARY_PAGES.has(top)) whenIdle("library", () => { saveScroll(); route(); }, 2500);
  });
  es.addEventListener("players", (e) => {
    if (events !== es) return;
    const d = JSON.parse(e.data);
    const before = devicesOverview() && roomSignature();
    if (receivePlayers(d.players, d.states, d.local_player)) connectEvents();
    if (devicesOverview() && before !== roomSignature()) {
      whenIdle("devices", () => { if (devicesOverview()) route(); });
    }
  });
}
// Pages that show the library, redrawn when it changes (an import, a scan).
const LIBRARY_PAGES = new Set(["music", "mix", "playlist", "album", "artist", "search", "books", "book", "series", "favourites", "christmas", "classical", "composer", "work"]);
// Run a refresh once the person isn't in the middle of something: typing,
// a dialog, a drag, a page still loading, or the tab out of sight.
const idleJobs = new Map();
function whenIdle(key, run, settle = 0) {
  clearTimeout(idleJobs.get(key));
  idleJobs.set(key, setTimeout(function attempt() {
    const el = document.activeElement;
    const busy = document.hidden || routing || document.querySelector("dialog[open]") || S.seeking || S.volDrag
      || (el && el.id !== "search" && (el.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(el.tagName)));
    if (busy) { idleJobs.set(key, setTimeout(attempt, 1500)); return; }
    idleJobs.delete(key);
    run();
  }, settle));
}
// The sidebar's "what the server is doing": lookups, scans, artwork.
let activityTimer = 0;
function renderActivity(a) {
  const box = $("#activity"); if (!box) return;
  S.activity = a;
  // Only while something is running, and for a few seconds after it ends.
  const LINGER = 8000;
  const row = (it, done) => h("div", { class: `act ${it.kind}${done ? " done" : ""}`, title: `${it.label}${it.detail ? `: ${it.detail}` : ""}` },
    h("b", {}, it.label), it.detail ? h("small", {}, done ? "Done" : it.detail) : null);
  const running = (a.running || []).filter((it) => it.kind !== "stream");
  const recent = (a.recent || []).filter((it) => it.finished && Date.now() - it.finished < LINGER).slice(0, 2);
  box.hidden = !running.length && !recent.length;
  box.replaceChildren(h("h3", {}, running.length ? "Working on" : "Finished"), ...running.map((it) => row(it)), ...recent.map((it) => row(it, true)));
  clearTimeout(activityTimer);
  if (recent.length) activityTimer = setTimeout(() => renderActivity(S.activity), Math.max(500, LINGER - (Date.now() - Math.max(...recent.map((it) => it.finished)))));
}
const liveTime = () => {
  const st = S.status; if (!st) return 0;
  let t = st.time || 0;
  if (st.mode === "play" && !waitingForPlayer) t += (performance.now() - statusAt) / 1000;
  return Math.min(t, st.duration || t);
};
// Position within the song for lyrics: radio songs are timed from when they started.
const lyricTime = () => {
  const cur = S.status?.playlist_loop?.[0];
  return cur?.song_start_ms ? (Date.now() - cur.song_start_ms) / 1000 : liveTime();
};
function volumeAvailable() {
  const player = S.players.find((p) => p.playerid === S.pid), status = S.status;
  if (!S.pid || mobile?.local || mobile?.isPhone(S.pid) || player?.local_volume || status?.local_volume ||
      status?.digital_volume_control === 0 || status?.player_connected === 0 || player?.connected === 0) return false;
  return !mobile || (mobile.online && status?.player_connected === 1 && status.digital_volume_control === 1);
}
function renderBar() {
  mobile?.selectMediaPlayer(S.pid);
  syncQueue();
  const volume = volumeAvailable();
  $(".app").classList.toggle("remote-volume-unavailable", !volume);
  if (!volume && !volumeTrigger?.volumeControl && $("#volpop").matches(":popover-open")) $("#volpop").hidePopover();
  paintSkips();
  if (barSkipped && S.status?.playlist_cur_index !== barSkipped.from) resetBar();
  $("#bar").classList.toggle("idle", !mobile?.local && (!S.status?.playlist_tracks || S.status.queue_finished));
  if (mobile?.paintBar()) return;
  const st = S.status, cur = st?.playlist_loop?.[0];
  $("#bar-title").textContent = cur ? cur.title : S.pid ? "Nothing playing" : "No player selected";
  // Live radio: the song (if any) and always the programme.
  const prog = st?.programme || cur?.programme;
  // The artist and album open their pages (the bar itself opens Now Playing).
  const book = !!st?.audiobook, local = cur && Number(cur.id) >= 0;
  const subParts = !cur ? [] : prog
    ? [[cur.title === prog.title ? [prog.station, prog.synopsis].filter(Boolean).join(": ") : [cur.artist, prog.title].filter(Boolean).join(", ")]]
    : [[cur.artist, showHref(cur) || (local && cur.artist_id ? (book ? `#/books/${cur.artist_id}` : `#/artist/${cur.artist_id}`) : null)],
       [cur.album, local && cur.album_id ? (book ? `#/book/${cur.album_id}` : `#/album/${cur.album_id}`) : null]].filter((x) => x[0]);
  const subKey = JSON.stringify([phone(), subParts]);
  const sub = $("#bar-sub");
  if (sub.dataset.key !== subKey) {
    sub.dataset.key = subKey;
    sub.replaceChildren(...subParts.flatMap(([t, href], i) => [i ? ", " : "", href && !phone() ? h("span", { class: "sub-link", role: "link", tabindex: "0", "data-href": href }, t) : t]));
  }
  const art = artOf(cur, 120);
  if ($("#bar-art").getAttribute("src") !== art) $("#bar-art").src = art;
  const playing = st?.mode === "play";
  const spoken = !!(st?.audiobook || podcastOf(st));
  $("#b-prev").hidden = $("#b-next").hidden = spoken || !!st?.live_input;
  for (const button of barSkipButtons) {
    button.hidden = !spoken;
    button.disabled = !st?.audiobook && !st?.can_seek;
  }
  const label = st?.live_input ? "Stop sharing" : playing ? "Pause" : "Play";
  const icon = st?.live_input ? ICONS.stop : playing ? ICONS.pausePlayback : ICONS.play;
  for (const button of [$("#b-play"), $("#now-ctl [data-bind=play]"), ...document.querySelectorAll("#book-now [data-bind=play]")]) if (button) {
    button.setAttribute("aria-label", label);
    button.querySelector("svg").innerHTML = icon;
  }
  paintProgress();
  if (!S.volDrag) {
    const v = selectedVolume();
    if (!volumeTrigger?.volumeControl) paintVolumePopup(v);
    paintVolumeIcons(v);
  }
  const notice = st?.parental_message || (st?.parental_stop_in != null ? `Stops in ${mins(st.parental_stop_in)}` : "");
  $("#b-notice").hidden = !notice; $("#b-notice").textContent = notice;
  document.title = cur && playing ? `${cur.title} on ${playerName(S.pid)}` : "Trill";
}
setInterval(() => {
  if (pickerOpen()) updatePickerTimers($(".picker-players"));
  // (Only on the page with players: elsewhere it would search the whole page.)
  const rooms = devicesOverview() && $(".rooms", view);
  if (rooms) updatePickerTimers(rooms);
  paintBedtime();
  if (mobile?.local) return;
  if (S.status?.mode !== "play") return;
  if (!S.seeking) paintClock();
  tickLyrics(lyricTime());
  tickListening();
  S.bookPage?.();
}, 250);
// Previous and Next, in the bar and on Now Playing: off when there's nothing
// before or after in the queue (a live station on its own, say), unless the
// queue repeats, DJ mode will add more, or it's stopped (a skip then plays).
function paintSkips() {
  const st = S.status, local = mobile?.local;
  const i = Number(st?.playlist_cur_index ?? -1), n = Number(st?.playlist_tracks || 0);
  const loops = Number(st?.["playlist repeat"] || 0) === 2 || st?.mode === "stop";
  // (Previous on the first track restarts it, if it can be restarted.)
  const prev = !local && (!st || !!st.live_input || n === 0 || (i <= 0 && !loops && !st.can_seek));
  const next = !local && (!st || !!st.live_input || n === 0 || (i + 1 >= n && !loops && st["playlist mode"] !== "on"));
  for (const b of [$("#b-prev"), $("#now-ctl [data-bind=prev]")]) if (b) b.disabled = !S.pid || prev;
  for (const b of [$("#b-next"), $("#now-ctl [data-bind=next]")]) if (b) b.disabled = !S.pid || next;
}
// Play/pause: show the new state at once; the server confirms a moment later.
function togglePlay() {
  if (mobile?.local) return act(() => mobile.control("toggle"))();
  if (S.status?.live_input) return cmd(["stop"]);
  const playing = S.status?.mode === "play";
  if (S.status) {
    const time = liveTime();
    const book = S.status.audiobook;
    if (book?.position_ms != null) book.position_ms += (time - (S.status.time || 0)) * 1000;
    S.status.time = time;
    statusAt = performance.now();
    S.status.mode = playing ? "pause" : "play";
    renderBar();
    tickListening();
  }
  cmd(playing ? ["pause", "1"] : ["play"]);
}
$("#b-play").onclick = togglePlay;
$("#b-prev").onclick = () => mobile?.local ? act(() => mobile.control("previous"))() : cmd(["playlist", "index", "-1"]);
$("#b-next").onclick = () => mobile?.local ? act(() => mobile.control("next"))() : cmd(["playlist", "index", "+1"]);

// ---------------------------------------------------------------- progress
// No slider: the player itself fills up as the track plays, and on tracks
// that can seek you drag left or right across it. Live radio shows how far
// through the programme you are.
const clock = (ms) => new Date(ms).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
function progressInfo() {
  const st = S.status; if (!st || st.mode === "stop" && !st.playlist_loop) return null;
  if (st.live_input) return { live: true, pos: 0, dur: 0 };
  const cur = st.playlist_loop?.[0];
  const prog = st.programme || cur?.programme;
  const dur = st.duration || 0;
  if (st.remote && !dur && !podcastOf(st)) {
    if (prog?.start_ms && prog.end_ms > prog.start_ms) {
      const now = Date.now();
      return { live: true, pos: Math.max(0, (now - prog.start_ms) / 1000), dur: (prog.end_ms - prog.start_ms) / 1000 };
    }
    return { live: true, pos: 0, dur: 0 };
  }
  return { pos: liveTime(), dur, seekable: !!st.can_seek && dur > 0 };
}
// The sliders, on Now Playing or a book's panel. Found from there: this runs
// all the time, and a search of the whole page is slow beside a long list.
const scrubbers = () => ["#now-ctl", "#book-now"].flatMap((id) => [...($(id)?.querySelectorAll(".scrubber") || [])]);
// The time labels: written only when the text actually changes.
let clockText = "", clockFor = null, tipped = false;
function paintClock(preview) {
  const p = progressInfo();
  const at = preview != null && p ? preview * p.dur : p?.pos || 0;
  // Live radio: how far into the programme, of its length (both tick like a
  // song's); just "Live" without programme details; nothing when stopped.
  const stopped = !S.status || S.status.mode === "stop";
  const a = stopped ? "" : p?.live ? (p.dur ? fmt(at) : "Live") : fmt(at);
  const b = stopped ? "" : p?.live ? (p.dur ? fmt(p.dur) : "") : fmt(p?.dur || 0);
  const nc = $("#now-ctl");
  // Keyed on the Now Playing controls too: a freshly drawn one starts at 0:00.
  // (Looking for these goes through the whole page, so only when there's a change.)
  if (preview != null || tipped) for (const tip of document.querySelectorAll(".scrub-tip")) tip.textContent = preview != null ? fmt(at) : "";
  tipped = preview != null;
  if (`${a}|${b}` === clockText && nc === clockFor) return;
  clockText = `${a}|${b}`; clockFor = nc;
  $("#b-prog").querySelectorAll(".sep").forEach((x) => (x.hidden = !a || !b));
  $("#b-time").textContent = a; $("#b-dur").textContent = b;
  $("#bar-time").textContent = a && b ? `${a} / ${b}` : a;
  if (nc) { nc.querySelector("[data-bind=time]").textContent = a; nc.querySelector("[data-bind=dur]").textContent = b; }
  for (const sl of [$("#b-prog"), ...scrubbers()]) {
    sl.setAttribute("aria-valuemin", "0"); sl.setAttribute("aria-valuemax", String(Math.round(p?.dur || 0)));
    sl.setAttribute("aria-valuenow", String(Math.round(at))); sl.setAttribute("aria-valuetext", b ? `${a} of ${b}` : a || "Stopped");
    sl.setAttribute("aria-disabled", String(!p?.seekable));
  }
}
// The progress fill, moved a screen pixel at a time. A CSS animation would
// redraw the page 60 times a second for a bar that takes most of a second to
// cross one pixel, which costs a phone battery. A preview (dragging) sets it
// directly.
let fillTimer = 0;
function runFill(preview) {
  clearTimeout(fillTimer);
  const p = progressInfo();
  const frac = preview != null ? preview : p && p.dur ? Math.min(1, Math.max(0, p.pos / p.dur)) : 0;
  let widest = 0;
  for (const el of [$("#bar"), ...scrubbers()]) {
    el.classList.toggle("seekable", !!p?.seekable);
    el.classList.toggle("timed", !!p?.dur);
    const pixels = Math.max(1, Math.round(el.clientWidth * devicePixelRatio));
    widest = Math.max(widest, pixels);
    // Out of sight it has no width: keep its place for when it's shown.
    const at = (el.clientWidth ? Math.round(frac * pixels) / pixels : frac).toFixed(5);
    if (el.style.getPropertyValue("--prog") !== at) el.style.setProperty("--prog", at);
  }
  if (S.status?.mode !== "play" || !p?.dur || p.pos >= p.dur) return;
  if (preview != null) { fillTimer = setTimeout(tickFill, 250); return; }
  // Again when it reaches the next pixel; at least every second, in case the
  // width changes, and at most ten times, or twice in the app: a phone's pixels
  // are tiny, and each step wakes its screen and processor.
  const pixel = p.dur * 1000 / widest;
  const next = (Math.floor(frac * widest + .5) + .5 - frac * widest) * pixel;
  fillTimer = setTimeout(tickFill, Math.min(1000, Math.max(mobile ? 500 : 100, next + 5)));
}
function tickFill() {
  if (mobile?.local) return;
  if (S.seeking) fillTimer = setTimeout(tickFill, 250); else runFill();
}
// (A status that lands mid-drag mustn't pull the bar from under the pointer.)
function paintProgress(preview = S.scrubPreview) { paintClock(preview); runFill(preview); }
// The position slider on Now Playing (music, books and podcasts alike): a
// track with a handle and a finger-sized strip around it to grab.
function scrubber(label) {
  const el = h("div", { class: "scrubber", role: "slider", tabindex: "0", "aria-label": label },
    h("div", { class: "scrub-track" }, h("span", { class: "scrub-rail" }, h("span", { class: "scrub-fill" })), h("i", { class: "scrub-knob" })),
    h("span", { class: "scrub-tip", "aria-hidden": "true" }));
  attachScrub(el, { slider: true });
  el.addEventListener("keydown", seekKeys);
  return el;
}
function seekKeys(e) {
  if (!progressInfo()?.seekable) return;
  const by = { ArrowRight: "+10", ArrowUp: "+10", ArrowLeft: "-10", ArrowDown: "-10" }[e.key];
  if (by) { e.preventDefault(); cmd(["time", by]); }
}
// A slider (`slider`): press anywhere on it and drag, or tap to jump there,
// with a finger or a mouse. The player bar: with a mouse, drag across it
// anywhere, or click the strip along its top. With a finger, grab the handle
// (anywhere on the strip along the top edge) and slide; a plain tap there
// still opens Now Playing, so it can't seek by accident.
let seeks = 0; // so an earlier seek finishing doesn't let go of a later drag
function attachScrub(el, { slider = false } = {}) {
  let start = null, dragging = false, frac = 0;
  let startY = 0;
  const fracAt = (x) => { const r = (el.querySelector(".scrub-track, .bar-track") || el).getBoundingClientRect(); return Math.min(1, Math.max(0, (x - r.left) / r.width)); };
  const show = (f) => { S.scrubPreview = f; paintProgress(f); tickListening(); };
  const begin = (e) => { seeks++; dragging = true; S.seeking = true; try { el.setPointerCapture(e.pointerId); } catch {} el.classList.add("scrubbing"); frac = fracAt(e.clientX); show(frac); };
  const seekTo = (f) => {
    const dur = progressInfo()?.dur || 0;
    // Not right at the end, which would skip to the next track or chapter.
    cmd(["time", Math.max(0, Math.min(f * dur, dur - .5)).toFixed(1)]);
    // Swallow the click that ends a drag (e.g. over the track's link), if
    // one comes: a finger's drag often ends without one, and the next tap
    // must still work.
    const swallow = (c) => { c.preventDefault(); c.stopPropagation(); };
    el.addEventListener("click", swallow, { capture: true, once: true });
    setTimeout(() => el.removeEventListener("click", swallow, { capture: true }), 400);
    // Live updates are ignored until now: ask where it is, so the time and
    // the bar don't go back to the old place until the next one.
    const seek = ++seeks;
    setTimeout(async () => {
      if (seek !== seeks) return;
      await Promise.race([refreshStatus(), new Promise((r) => setTimeout(r, 1000))]);
      if (seek === seeks) S.seeking = false;
    }, 600);
  };
  el.addEventListener("pointerdown", (e) => {
    if (e.button !== 0 || e.target.closest("button, input, select, [data-noscrub]")) return;
    if (!progressInfo()?.seekable) return;
    if (!slider && e.pointerType !== "mouse" && !e.target.closest(".bar-track")) return;
    start = e.clientX; startY = e.clientY; dragging = false;
    if (slider) { e.preventDefault(); begin(e); }
  });
  el.addEventListener("contextmenu", (e) => { if (dragging) e.preventDefault(); });
  el.addEventListener("pointermove", (e) => {
    if (start == null) return;
    if (!dragging) {
      const dx = Math.abs(e.clientX - start), dy = Math.abs(e.clientY - startY);
      // A finger heading up the bar is a swipe to Now Playing: let it be.
      if (e.pointerType !== "mouse" && dy > 8 && dy > dx) { start = null; return; }
      if (dx > (e.pointerType === "mouse" ? 8 : 4)) begin(e);
    }
    if (dragging) { frac = fracAt(e.clientX); show(frac); }
  });
  const end = (e) => {
    if (start == null) return;
    if (dragging && e.type === "pointerup") seekTo(frac);
    else if (dragging) setTimeout(() => (S.seeking = false), 0);
    else if (e.type === "pointerup" && e.pointerType === "mouse" && (e.target.closest(".bar-track") || e.clientY - el.getBoundingClientRect().top <= 16) && progressInfo()?.seekable) {
      S.seeking = true; show(fracAt(e.clientX)); seekTo(fracAt(e.clientX));
    }
    start = null; dragging = false; el.classList.remove("scrubbing");
    if (S.scrubPreview != null) { S.scrubPreview = null; if (!S.seeking) { paintProgress(); tickListening(); } }
  };
  el.addEventListener("pointerup", end);
  el.addEventListener("pointercancel", end);
}
attachScrub($("#bar"));
// Phones: swipe the mini player up to open Now Playing, or, for music,
// sideways to skip. The whole card (cover, title, controls) slides with the
// finger and the song it would go to slides in alongside, as its own card;
// it skips past a fifth of the bar's width or on a quick flick (else it
// springs back).
// Books and podcasts don't skip this way: a slip would lose the listener's
// place. The seek strip along the top is left to the handle.
let barTouch = null, barSkipped = null;
const barSlides = () => [$("#bar-np"), $(".bar .transport")];
const peekArt = h("img", { alt: "" });
const peekTitle = h("b"), peekSub = h("small");
const peekPlay = h("span", { class: "ico main" });
const barPeek = h("div", { class: "bar-peek", "aria-hidden": "true" },
  h("span", { class: "np" }, peekArt, h("span", { class: "np-text" }, peekTitle, peekSub)),
  peekPlay);
$("#bar").append(barPeek);
// Where a swipe could go: the queue index before and after (-1: somewhere,
// but not known which song), or null.
function skipTargets() {
  const st = S.status;
  if (!st || mobile?.local) return { prev: mobile?.local ? -1 : null, next: mobile?.local ? -1 : null };
  const i = Number(st.playlist_cur_index ?? -1), n = Number(st.playlist_tracks || 0);
  const loops = Number(st["playlist repeat"] || 0) === 2;
  if (n === 0 || i < 0) return { prev: null, next: null };
  return {
    prev: i > 0 ? i - 1 : loops && n > 1 ? n - 1 : null,
    next: i + 1 < n ? i + 1 : (loops && n > 1) || st.mode === "stop" ? 0 : st["playlist mode"] === "on" ? -1 : null,
  };
}
const peekSongs = new Map();
function paintPeek(index, dir) {
  const show = (song) => {
    peekTitle.textContent = song?.title || (dir === "next" ? "Next song" : "Previous song");
    peekSub.textContent = song ? [song.artist, song.album].filter(Boolean).join(", ") : "";
    const art = artOf(song, 120);
    if (peekArt.getAttribute("src") !== art) peekArt.src = art;
  };
  peekPlay.innerHTML = $("#b-play").innerHTML;
  const key = `${S.pid}|${S.status?.playlist_timestamp}|${index}`;
  show(peekSongs.get(key));
  if (index == null || index < 0 || mobile?.local || peekSongs.has(key)) return;
  rpc(S.pid, ["status", String(index), "1", TAGS]).then((r) => {
    const song = r?.playlist_loop?.[0]; if (!song) return;
    peekSongs.set(key, song);
    if (barTouch?.peek === index) show(song);
  }, () => {});
}
// Lay the card and the incoming one out for a finger at dx.
function slideBar(dx, dir, width) {
  for (const el of barSlides()) el.style.transform = `translateX(${dx}px)`;
  barPeek.style.transform = `translateX(${dir === "next" ? width + dx : -width + dx}px)`;
}
function settleBar(go, width) {
  const ease = "transform .22s cubic-bezier(.2, .8, .3, 1)";
  for (const el of [...barSlides(), barPeek]) el.style.transition = ease;
  slideBar(go === "next" ? -width : go === "prev" ? width : 0, barTouch?.dir || "next", width);
  if (!go) { setTimeout(resetBar, 230); return; }
  // The new card stays until the player has moved on (or a moment has passed).
  barSkipped = { from: S.status?.playlist_cur_index, timer: setTimeout(resetBar, 1200) };
}
function resetBar() {
  clearTimeout(barSkipped?.timer); barSkipped = null;
  for (const el of [...barSlides(), barPeek]) { el.style.transition = "none"; el.style.transform = ""; }
  $("#bar").classList.remove("swiping");
}
$("#bar").addEventListener("touchstart", (e) => {
  const t = e.touches[0];
  barTouch = e.touches.length === 1 && phone() && !barSkipped ? { id: t.identifier, x: t.clientX, y: t.clientY, mode: null,
    canSkip: !e.target.closest(".bar-track, input") && !(S.status?.live_input || S.status?.audiobook || podcastOf(S.status)) } : null;
}, { passive: true });
$("#bar").addEventListener("touchmove", (e) => {
  const b = barTouch; if (!b || S.seeking) return;
  const t = Array.from(e.touches).find((touch) => touch.identifier === b.id); if (!t) return;
  const dx = t.clientX - b.x, dy = t.clientY - b.y;
  if (!b.mode && Math.hypot(dx, dy) > 10) {
    b.mode = b.canSkip && Math.abs(dx) > 1.3 * Math.abs(dy) ? "skip" : "other";
    if (b.mode === "skip") {
      b.width = $("#bar").clientWidth; b.targets = skipTargets();
      for (const el of [...barSlides(), barPeek]) el.style.transition = "none";
      $("#bar").classList.add("swiping");
    }
  }
  if (b.mode !== "skip") return;
  e.preventDefault();
  const dir = dx < 0 ? "next" : "prev", target = b.targets[dir];
  if (b.dir !== dir) { b.dir = dir; b.peek = target; paintPeek(target, dir); }
  // Nowhere to go that way: it only gives a little, and nothing comes in.
  barPeek.hidden = target == null;
  slideBar(target == null ? Math.sign(dx) * Math.min(24, Math.abs(dx) / 4) : dx, dir, b.width);
  // Far enough (a fifth of the bar), or a quick flick of any real length.
  const now = performance.now();
  b.v = b.t ? (t.clientX - b.lx) / Math.max(1, now - b.t) : 0;
  b.t = now; b.lx = t.clientX;
  b.go = target != null && Math.abs(dx) > b.width / 5 ? dir : null;
  b.flick = target != null && Math.abs(dx) > 24 && Math.sign(b.v) === Math.sign(dx) && Math.abs(b.v) > .45 ? dir : null;
}, { passive: false });
$("#bar").addEventListener("touchcancel", () => { if (barTouch?.mode === "skip") settleBar(null, barTouch.width); barTouch = null; });
$("#bar").addEventListener("touchend", (e) => {
  const b = barTouch;
  if (!b || S.seeking) { barTouch = null; return; }
  const end = Array.from(e.changedTouches).find((touch) => touch.identifier === b.id);
  if (b.mode === "skip") {
    e.preventDefault();
    // A flick still moving when the finger lifts counts too.
    if (!b.go && b.flick && performance.now() - b.t < 80) b.go = b.flick;
    settleBar(b.go, b.width);
    barTouch = null;
    if (!b.go) return;
    navigator.vibrate?.(10);
    if (mobile?.local) act(() => mobile.control(b.go === "next" ? "next" : "previous"))();
    else cmd(["playlist", "index", b.go === "next" ? "+1" : String(b.targets.prev)]);
    return;
  }
  barTouch = null;
  if (end && b.y - end.clientY >= 38 && b.y - end.clientY > 1.3 * Math.abs(end.clientX - b.x)) {
    e.preventDefault();
    location.hash = "#/now";
  }
}, { passive: false });
// The mini player takes a deep shade of the cover's colour.
$("#bar-art").addEventListener("load", (e) => {
  let tint = "";
  try {
    const c = document.createElement("canvas"); c.width = c.height = 8;
    const g = c.getContext("2d", { willReadFrequently: true });
    g.drawImage(e.target, 0, 0, 8, 8);
    const d = g.getImageData(0, 0, 8, 8).data;
    let r = 0, gr = 0, b = 0, n = 0;
    for (let i = 0; i < d.length; i += 4) {
      // Lean towards the colourful pixels, not greys.
      const w = 1 + (Math.max(d[i], d[i + 1], d[i + 2]) - Math.min(d[i], d[i + 1], d[i + 2])) / 32;
      r += d[i] * w; gr += d[i + 1] * w; b += d[i + 2] * w; n += w;
    }
    tint = `rgb(${Math.round(r / n)} ${Math.round(gr / n)} ${Math.round(b / n)})`;
  } catch {} // cross-origin art (the phone app): no tint
  $(".app").style.setProperty("--bar-tint", tint || "var(--glass)");
});
// Tapping anywhere on the player bar (not a button) opens Now Playing.
// (The path is checked, not e.target: pressing play swaps the icon, so the
// element tapped may no longer be inside its button by now.)
$("#bar").addEventListener("click", (e) => {
  if (e.composedPath().some((el) => el instanceof Element && el.matches("button, input, a, select, label"))) return;
  location.hash = "#/now";
});
$("#b-prog").addEventListener("keydown", seekKeys);
// Artist and album links inside the player bar (itself a link to Now Playing).
$("#bar-sub").addEventListener("click", (e) => {
  const l = e.target.closest("[data-href]"); if (!l) return;
  e.preventDefault(); e.stopPropagation(); location.hash = l.dataset.href;
}, true);
$("#bar-sub").addEventListener("keydown", (e) => {
  const l = e.target.closest("[data-href]"); if (!l || e.key !== "Enter") return;
  e.preventDefault(); e.stopPropagation(); location.hash = l.dataset.href;
});
let volSending = false, volumeTrigger;
const volWaiting = new Map(), volLatest = new Map(), volSettle = new Map();
function selectedVolume() {
  return Math.abs(S.status?.["mixer volume"] ?? 0);
}
// The icon's arcs light up as the volume rises; a cross means silent.
function paintVolumeIcon(button, v = selectedVolume()) {
  const silent = !v || Number(S.status?.["mixer volume"]) < 0;
  button.style.setProperty("--cross", silent ? "1" : "0");
  for (const i of [1, 2, 3]) button.style.setProperty(`--arc${i}`, silent ? "0" : String(0.22 + 0.78 * Math.max(0, Math.min(1, v / 33 - i + 1))));
  const label = silent ? "Volume, silent" : `Volume, ${v}%`;
  button.title = label;
  button.setAttribute("aria-label", label);
}
const paintVolumeIcons = (v) => { for (const b of document.querySelectorAll('[popovertarget="volpop"]')) paintVolumeIcon(b, v); };
function paintVolumePopup(v) {
  $("#pv-range").value = v;
  $("#pv-num").textContent = v;
}
// The newest volume for each player, sent at a steady rate while a slider
// moves. One request at a time, so the last value sent is the last to arrive.
async function sendVolume(player, v, failed = () => {}) {
  volWaiting.set(player, { v, failed });
  clearTimeout(volSettle.get(player));
  volLatest.set(player, v);
  if (volSending) return;
  volSending = true;
  while (volWaiting.size) {
    const [id, next] = volWaiting.entries().next().value;
    volWaiting.delete(id);
    await Promise.all([
      rpc(id, ["mixer", "volume", next.v], { signal: AbortSignal.timeout(3000) }).catch((e) => next.failed(e)),
      new Promise((done) => setTimeout(done, 80)),
    ]);
    // Status events can trail the reply, so hold the last value a little longer.
    if (!volWaiting.has(id)) volSettle.set(id, setTimeout(() => volLatest.delete(id), 1000));
  }
  volSending = false;
}
// The selected player's volume controls go through here, and follow each other.
function setVol(v, done) {
  if (!volumeAvailable()) return;
  v = Math.max(0, Math.min(100, Math.round(v)));
  S.volDrag = !done;
  if (!volumeTrigger?.volumeControl) paintVolumePopup(v);
  const player = S.pid;
  if (S.status) S.status["mixer volume"] = v;
  paintVolumeIcons(v);
  sendVolume(player, v);
  if (done) setTimeout(refreshStatus, 1200);
}
function setPopupVolume(value, done) {
  const control = volumeTrigger?.volumeControl;
  if (!control) { setVol(value, done); return; }
  const v = Math.max(0, Math.min(100, Math.round(value)));
  paintVolumePopup(v);
  control.value = v;
  if (done) control.dispatchEvent(new Event("change"));
}
$("#pv-range").addEventListener("input", (e) => setPopupVolume(e.target.value));
$("#pv-range").addEventListener("change", (e) => setPopupVolume(e.target.value, true));
function stepPopupVolume(direction) {
  setPopupVolume(Number($("#pv-range").value) + direction * 5, true);
}
$("#pv-down").addEventListener("click", () => stepPopupVolume(-1));
$("#pv-up").addEventListener("click", () => stepPopupVolume(1));
// The Android app's volume keys, when they move a home player rather than the
// phone: step the volume and show the pill while the key is held, as Android's
// own volume panel would. It closes itself unless someone has touched it.
let volumeKeyClose = null;
function volumeKey(direction) {
  if (!volumeAvailable()) return false;
  const popup = $("#volpop");
  clearTimeout(volumeKeyClose);
  if (!popup.matches(":popover-open")) {
    volumeTrigger = [...document.querySelectorAll('.view.now [popovertarget="volpop"], #b-volbtn')]
      .find((button) => button.offsetParent) || $("#bar");
    popup.showPopover();
    volumeKeyClose = 0;
  }
  if (volumeTrigger?.volumeControl) stepPopupVolume(direction);
  else setVol(Number($("#pv-range").value) + direction * 5);
  return true;
}
function volumeKeyUp() {
  if (!volumeTrigger?.volumeControl && S.volDrag) setVol(Number($("#pv-range").value), true);
  if (volumeKeyClose === null) return;
  volumeKeyClose = setTimeout(() => { volumeKeyClose = null; $("#volpop").hidePopover(); }, 1500);
}
$("#volpop").addEventListener("pointerdown", () => { clearTimeout(volumeKeyClose); volumeKeyClose = null; });
// The wheel over a volume button or the open pill. To be safe: a scroll that
// began elsewhere (and is still coasting) doesn't count, a turn of the wheel is
// 2 steps, and one continuous scroll can't raise the volume by more than 10.
let wheelElsewhere = -Infinity, wheelAt = -Infinity, wheelSum = 0, wheelRise = 0, wheelDone;
document.addEventListener("wheel", (e) => {
  if (!e.target.closest?.('#volpop, [popovertarget="volpop"]')) wheelElsewhere = e.timeStamp;
}, { passive: true, capture: true });
function wheelVolume(el) {
  el.addEventListener("wheel", (e) => {
    if (e.ctrlKey || !volumeAvailable()) return;
    e.preventDefault();
    if (e.timeStamp - wheelElsewhere < 250) { wheelElsewhere = e.timeStamp; return; }
    if (e.timeStamp - wheelAt > 300) wheelSum = wheelRise = 0;
    wheelAt = e.timeStamp;
    wheelSum -= e.deltaY * (e.deltaMode === 1 ? 33 : e.deltaMode === 2 ? 100 : 1);
    let steps = Math.max(-4, Math.min(4, Math.trunc(wheelSum / 50)));
    if (!steps) return;
    wheelSum %= 50;
    if (steps > 0) { steps = Math.min(steps, 10 - wheelRise); wheelRise += steps; }
    const popup = $("#volpop");
    if (!popup.matches(":popover-open")) {
      volumeTrigger = el;
      popup.showPopover();
      volumeKeyClose = 0;
    }
    clearTimeout(volumeKeyClose);
    setPopupVolume(Number($("#pv-range").value) + steps);
    clearTimeout(wheelDone);
    wheelDone = setTimeout(() => {
      if (volumeTrigger?.volumeControl) setPopupVolume(Number($("#pv-range").value), true);
      volumeKeyUp();
    }, 250);
  }, { passive: false });
  return el;
}
wheelVolume($("#volpop"));
wheelVolume($("#b-volbtn"));
document.addEventListener("click", (e) => {
  const trigger = e.target.closest('[popovertarget="volpop"]');
  if (trigger) volumeTrigger = trigger;
}, true);
// Keep the shared vertical popover next to the button that opened it.
$("#volpop").addEventListener("beforetoggle", (e) => {
  if (e.newState !== "open") { volumeTrigger = null; clearTimeout(volumeKeyClose); volumeKeyClose = null; return; }
  const popup = e.currentTarget;
  const trigger = e.source || volumeTrigger || $(".view.now .vol-btn, .view.now .book-volume") || $("#b-volbtn");
  volumeTrigger = trigger;
  paintVolumePopup(trigger.volumeControl?.value ?? selectedVolume());
  const r = trigger.getBoundingClientRect();
  const above = r.top - 16, below = innerHeight - r.bottom - 16;
  const openAbove = above >= below;
  const room = Math.max(above, below);
  const fitsBesideButton = room >= 168;
  popup.style.top = !fitsBesideButton ? "8px" : openAbove ? "" : `${r.bottom + 8}px`;
  popup.style.bottom = fitsBesideButton && openAbove ? `${innerHeight - r.top + 8}px` : "";
  popup.style.right = `${Math.max(8, innerWidth - r.right)}px`;
  popup.style.maxHeight = `${fitsBesideButton ? room : innerHeight - 16}px`;
});

// ---------------------------------------------------------------- search
let searchTimer;
$("#search").addEventListener("keydown", (e) => {
  if (e.key === "Escape" && !view.classList.contains("now")) { e.target.value = ""; e.target.blur(); if (location.hash.startsWith("#/search")) history.length > 1 ? history.back() : (location.hash = "#/music"); }
  // Enter moves on to the first mix offered, and Enter again plays it.
  const mix = e.key === "Enter" && location.hash === `#/search/${enc(e.target.value.trim())}` && $(".best-mixes button", view);
  if (mix) { e.preventDefault(); mix.focus(); }
});
$("#search").addEventListener("input", () => {
  clearTimeout(searchTimer);
  if (mobile?.offlineSearch()) return;
  searchTimer = setTimeout(() => { const q = $("#search").value.trim(); location.hash = q ? `#/search/${enc(q)}` : "#/music"; }, 250);
});

// ---------------------------------------------------------------- routing
const view = $("#view");
// The Christmas menu shows from 1 to 26 December.
const christmasLink = $('.side-music a[href="#/christmas"]');
function syncChristmas() {
  const d = new Date();
  christmasLink.hidden = !(d.getMonth() === 11 && d.getDate() <= 26);
}
let currentSection = "";
function setSection(sec) {
  currentSection = sec;
  syncChristmas(); // a tab can stay open past the end of the season
  $('.side-music a[href="#/favourites"]').hidden = !S.pid && !S.me;
  const subpage = (/^#\/(?:tour|guide)\//.test(location.hash) || location.hash === "#/tours") ? "#/guides" : location.hash;
  const active = sec === "music"
    && [...document.querySelectorAll(".side-music a")].find((a) => !a.hidden && a.hash === subpage);
  for (const a of document.querySelectorAll("[data-sec], .side-music a")) {
    const current = active && a.closest(".side") ? a === active : a.dataset.sec === sec;
    a.setAttribute("aria-current", current ? "page" : "false");
  }
}

// The logo at the top of the menu opens and closes it. On phones, the
// top bar's logo opens the desktop navigation as a modal. Keep the
// desktop collapse preference independent of the drawer.
const sidebar = $("#sections"), sidebarToggle = $("#side-toggle"), sideDrawer = $(".side-drawer");
const mobileLogo = $(".mobile-logo"), searchPlaceholder = $("#search").placeholder;
function syncSidebar() {
  const collapsed = landscape() || !phone() && store.get("sidebar_collapsed") === "1";
  $(".app").classList.toggle("sidebar-collapsed", collapsed);
  sidebarToggle.title = landscape() ? "Home" : phone() ? "Close menu" : collapsed ? "Open menu" : "Close menu";
  sidebarToggle.setAttribute("aria-label", sidebarToggle.title);
  if (landscape()) sidebarToggle.removeAttribute("aria-expanded");
  else sidebarToggle.setAttribute("aria-expanded", String(!collapsed));
  $("#search").placeholder = phone() ? "Search" : searchPlaceholder;
  setSection(currentSection);
}
mobileLogo.addEventListener("click", () => {
  sideDrawer.append(sidebar);
  sideDrawer.showModal();
  sidebarToggle.focus({ preventScroll: true });
});
sidebarToggle.addEventListener("click", () => {
  if (sideDrawer.open) return sideDrawer.close();
  if (landscape()) { location.hash = "#/music"; return; } // always collapsed here
  store.set("sidebar_collapsed", $(".app").classList.contains("sidebar-collapsed") ? "0" : "1");
  syncSidebar();
});
sideDrawer.addEventListener("click", (e) => {
  if (e.target.closest("a, #side-random")) sideDrawer.close();
}, true);
sideDrawer.addEventListener("close", () => {
  sideDrawer.before(sidebar);
});
phoneLayout.addEventListener("change", () => {
  if (sideDrawer.open) sideDrawer.close();
  syncSidebar();
});
landscapeLayout.addEventListener("change", () => { syncSidebar(); placeHeadTools(); tickLyrics(lyricTime(), true); syncBars(); });
// The app colours the phone's own edges, around the page. They go dark with
// bedtime mode, and with Now Playing when it fills a phone on its side.
let barsColour = null;
function syncBars() {
  if (!mobile?.setDarkBars) return;
  const dark = bedtimeMode.on || (landscape() && view.classList.contains("now"));
  const colour = dark ? getComputedStyle(document.documentElement).getPropertyValue("--glass").trim() : null;
  if (colour === barsColour) return;
  barsColour = colour;
  mobile.setDarkBars(colour);
}
new MutationObserver(syncBars).observe(view, { attributes: true, attributeFilter: ["class"] });
// On its side a phone has one row for a page's title and tabs, which stays put.
// The page's tools scroll with what they sort: below that row, or with the
// recent albums on Featured.
let headTools = null;
function placeHeadTools() {
  if (headTools && !view.contains(headTools.tools)) headTools = null;
  if (!landscape()) {
    if (headTools) headTools.head.append(headTools.tools);
    headTools = null;
    return;
  }
  const tools = view.querySelector(":scope > * > .head:first-child > .catalogue-tools");
  if (!tools) return;
  headTools = { head: tools.parentElement, tools };
  const shelves = tools.classList.contains("recent-layout") && $(".featured-shelves", view);
  if (shelves) shelves.before(tools); else headTools.head.after(tools);
}
$("#now-close").addEventListener("click", () => closeNowPlaying());
syncSidebar();
// ---------------------------------------------------------------- scroll memory
// Pages scroll inside #view, so the browser can't restore the position on
// Back. Each history entry gets an id; its scroll positions (the page, and
// marked inner lists) are kept and put back once the page has rendered.
const scrollMem = (() => { try { return JSON.parse(sessionStorage.getItem("scroll") || "{}"); } catch { return {}; } })();
let routing = false, saveTimer = 0, guideReading = null;
function entryKey() {
  if (!history.state?.k) history.replaceState({ ...(history.state || {}), k: randomId() }, "");
  return history.state.k;
}
const innerScroll = () => Object.fromEntries([...view.querySelectorAll("[data-keep-scroll]")].map((el) => [el.dataset.keepScroll, el.scrollTop]));
// While scrolling, `quick` keeps the inner lists' last known positions: finding
// them searches the whole page, so that waits for the timer.
function saveScroll(quick) {
  if (routing || location.hash !== lastHash) return;
  const key = entryKey(), pos = { view: view.scrollTop };
  if (guideReading) {
    pos.guide = { hash: location.hash, ...guideReading.anchor };
  } else {
    Object.assign(pos, quick ? { ...scrollMem[key], ...pos } : innerScroll());
  }
  scrollMem[key] = pos;
  clearTimeout(saveTimer);
  saveTimer = setTimeout(() => {
    if (quick && !guideReading && !routing && location.hash === lastHash && history.state?.k === key) Object.assign(pos, innerScroll());
    const keys = Object.keys(scrollMem);
    for (const k of keys.slice(0, Math.max(0, keys.length - 100))) delete scrollMem[k];
    try { sessionStorage.setItem("scroll", JSON.stringify(scrollMem)); } catch {}
  }, 300);
}
view.addEventListener("scroll", () => guideReading ? guideReading.schedule() : saveScroll(true), { passive: true });
view.addEventListener("scroll", (e) => { if (e.target !== view && e.target.dataset?.keepScroll) saveScroll(); }, { capture: true, passive: true });
// Put a page's positions back; parts that load later make it taller, so
// keep trying for a moment, unless the person starts scrolling themselves.
let restoreStop = null;
function restoreScroll(pos) {
  restoreStop?.();
  $(".album-catalogue", view)?.settle?.(); // the page's full height, before going down it
  const apply = () => {
    let done = true;
    for (const [name, top] of Object.entries(pos || {})) {
      if (name === "guide") continue;
      const el = name === "view" ? view : view.querySelector(`[data-keep-scroll="${name}"]`);
      if (!el) { done = false; continue; }
      if (Math.abs(el.scrollTop - top) > 1) el.scrollTop = top;
      if (Math.abs(el.scrollTop - top) > 1) done = false;
    }
    return done;
  };
  if (apply()) return;
  const ro = new ResizeObserver(() => { if (apply()) stop(); });
  const stop = () => { ro.disconnect(); clearTimeout(t); for (const ev of ["wheel", "touchstart", "keydown", "pointerdown"]) view.removeEventListener(ev, stop); restoreStop = null; };
  const t = setTimeout(stop, 3000);
  for (const ev of ["wheel", "touchstart", "keydown", "pointerdown"]) view.addEventListener(ev, stop, { passive: true });
  for (const el of view.children) ro.observe(el);
  for (const el of view.querySelectorAll("[data-keep-scroll], .shelf, .tiles")) ro.observe(el);
  restoreStop = stop;
}

const RANDOM_GRID_HASH = "#/random-grid";
const randomGridEntries = new Map();
let randomGrid;
let focusGridLauncher = false;

function openRandomGrid(entry) {
  saveScroll();
  const key = randomId();
  randomGridEntries.set(key, entry);
  if (randomGridEntries.size > 4) randomGridEntries.delete(randomGridEntries.keys().next().value);
  history.pushState({ k: key, randomGridFromRail: true }, "", RANDOM_GRID_HASH);
  lastHash = location.hash;
  route();
}

function closeRandomGrid() {
  if (history.state?.randomGridFromRail) history.back();
  else location.replace("#/music");
}

async function showRandomGrid() {
  const key = entryKey();
  const isOpen = () => randomGrid?.key === key && document.querySelector(".random-grid-dialog[open]");
  if (isOpen()) return;
  const { mountRandomGrid, randomGridSession } = await import("/ui/random-grid.js");
  if (location.hash !== RANDOM_GRID_HASH || history.state?.k !== key || isOpen()) return;
  randomGrid?.unmount();
  randomGrid = null;
  let entry = randomGridEntries.get(key);
  if (!entry) {
    entry = { player: S.pid };
    randomGridEntries.set(key, entry);
    if (randomGridEntries.size > 4) randomGridEntries.delete(randomGridEntries.keys().next().value);
  }
  entry.session ??= randomGridSession(entry);
  const unmount = mountRandomGrid(entry.session, {
    make: h,
    closeIcon: svgIcon("close"),
    cover: (album, size) => album.artwork_track_id == null ? "" : cover(album.artwork_track_id, size),
    load: (offset, batch, seed, signal) => rpc(entry.player, [
      "albums", offset, batch, "tags:aj", "sort:random", `shuffle_seed:${seed}`, ...(entry.filters || []),
    ], { signal }),
    close: closeRandomGrid,
    options: (album, anchor, event) => afterPress(event, () =>
      openMoreMenu(anchor, collectionMenu(album.album, [`album_id:${album.id}`], albumExtras(album), album.artist))),
    fullscreen: mobile?.setGridFullscreen,
    open: (album) => { location.hash = `#/album/${enc(album.id)}`; },
  });
  randomGrid = { key, unmount };
}

async function route() {
  if (bedtimeMode.on && location.hash !== "#/now") {
    history.replaceState(null, "", "#/now");
    lastHash = location.hash;
  }
  if (location.hash === RANDOM_GRID_HASH && (!mobile || mobile.online)) {
    try { await showRandomGrid(); } catch (error) {
      if (location.hash === RANDOM_GRID_HASH) {
        toast(error.message || "Couldn't open the album grid", true);
        closeRandomGrid();
      }
    }
    return;
  }
  randomGrid?.unmount();
  randomGrid = null;
  guideReading?.destroy();
  guideReading = null;
  routing = true;
  try { await routeNow(); } finally {
    routing = false;
    // A new page starts at the top; a page returned to is where it was left.
    const saved = scrollMem[entryKey()];
    guideReading = $(".guide-reader", view)?.reading;
    if (guideReading) {
      restoreStop?.();
      guideReading.mount(saved);
    } else restoreScroll(saved || { view: 0 });
    const [, page, , section] = location.hash.split("/");
    if (!saved && page === "search" && section) jumpToSearchSection(section);
    if (focusGridLauncher) {
      focusGridLauncher = false;
      view.querySelector(".random-grid-launch")?.focus({ preventScroll: true });
    }
  }
}
function providerForUrl(url) {
  return url && S.providers.find((p) => p.prefix && url.startsWith(p.prefix));
}

const providerPath = (id) => `#/radio/provider/${enc(id)}`;
const APPLE_PODCASTS = "apple-podcasts";
const INTERNET_RADIO = { id: "internet-radio", navigation: { live: true, label: "Internet Radio" } };
const PODCASTS = { id: "podcasts", navigation: { recorded: true, rss: true, label: "Podcasts" } };
async function refreshPluginNavigation() {
  const [response] = await Promise.all([api("GET", "/api/plugins/navigation").catch(() => null), refreshTourNavigation()]);
  if (!response) return;
  S.providers = response.plugins || [];
}

async function routeNow() {
  const [, top = "music", a, b, c, d] = (location.hash || "#/music").split("/");
  const arg = a && decodeURIComponent(a);
  view.className = "view";
  S.refreshListening = null;
  if (mobile && (!mobile.online || top === "downloads" || (top === "now" && mobile.local))) {
    setSection("downloads");
    return mobile.render(top);
  }
  const needsServer = mobile?.demoPage(top);
  if (needsServer) {
    setSection(["radio", "settings"].includes(top) ? top : "music");
    view.replaceChildren(needsServer);
    return;
  }
  // Leaving the results clears the search box.
  if (top !== "search" && document.activeElement !== $("#search")) $("#search").value = "";
  const sec = { mix: "music", playlist: "music", album: "music", artist: "music", search: "music", book: "books", series: "books", favourites: "music", home: "music", christmas: "music", source: "radio", bbc: "radio", podcasts: "radio", now: "", tour: "music", tours: "music", guide: "music", guides: "music", composer: "classical", work: "classical" }[top] ?? top;
  setSection(sec);
  try {
    let content;
    switch (top) {
      case "home": location.replace("#/music"); return;
      case "music": content = await musicView(arg || "featured"); break;
      case "mix": content = await mixView(arg, b); break;
      case "playlist": content = await playlistView(arg); break;
      case "album": content = await albumView(arg, b, c); break;
      case "artist": content = arg === "name" ? await outsideArtistView(decodeURIComponent(b || ""))
        // A composer's artist page is their composer page.
        : !b && S.composerArtists?.[arg] ? await composerView(S.composerArtists[arg]) : await artistView(arg, b); break;
      case "search": content = await searchView(arg || ""); break;
      case "classical": content = await classicalView(arg || "discover", b); break;
      case "composer": content = await composerView(arg); break;
      case "work": content = await workView(arg); break;
      case "books": content = await booksView(/^\d+$/.test(arg) ? arg : null); break;
      case "book": content = await bookView(arg); break;
      case "series": content = await seriesView(arg); break;
      case "radio":
        if (arg === "live" || arg === "recorded") {
          location.replace(arg === "recorded" && b ? `${providerPath(decodeURIComponent(b))}${c ? `/${c}` : ""}${d ? `/${d}` : ""}` : "#/radio");
          return;
        }
        content = await radioView(b && decodeURIComponent(b), c && decodeURIComponent(c), d && decodeURIComponent(d));
        break;
      case "bbc": location.replace(`${providerPath("bbc")}${a ? `/${a}` : ""}`); return;
      case "source": location.replace(`${providerPath(arg)}${b ? `/${b}` : ""}`); return;
      case "podcasts": location.replace(`${providerPath(APPLE_PODCASTS)}${a ? `/${a}` : ""}${b ? `/${b}` : ""}`); return;
      case "favourites": content = await favouritesView(); break;
      case "christmas": content = await christmasView(); break;
      case "guides": case "tours": content = await toursView(); break;
      case "guide": case "tour": {
        const hash = location.hash;
        content = await tourView(arg || "");
        if (hash !== location.hash) return;
        break;
      }
      case "now": view.className = "view now"; S.lyrics.id = null; renderNow(); renderBar(); return;
      case "players": location.replace("#/settings/devices"); return;
      case "player": location.replace(arg ? playerSettingsUrl(arg) : "#/settings/devices"); return;
      case "household": location.replace("#/settings/parental"); return;
      case "medic": content = await medicView(arg, b); break;
      case "settings": content = await settingsView(arg === "players" ? "devices" : arg || "preferences", ["players", "devices", "preferences", "security", "activity"].includes(arg) && b ? decodeURIComponent(b) : null); break;
      default: content = await musicView("featured");
    }
    const bedtime = top === "music" || (top === "books" && !arg);
    view.replaceChildren(...(bedtime ? [h("div", { class: "bedtime-slot", hidden: true })] : []), content);
    placeHeadTools();
    // The last music and radio tabs can sit off the edge of a phone.
    const currentTab = view.querySelector(".head > nav.seg [aria-current=page]");
    if (currentTab && currentTab.parentNode.scrollWidth > currentTab.parentNode.clientWidth) {
      currentTab.scrollIntoView({ block: "nearest", inline: "nearest" });
    }
    if (top === "book") S.bookPage?.();
    if (bedtime) refreshBedtimeBanner();
  } catch (e) {
    view.replaceChildren(empty("Something went wrong loading this page", e.message));
  }
}

async function playBedtime(player, ...args) {
  const guard = await playbackGuard(player, [], { canKeep: false });
  if (!guard) return;
  const result = await rpc(player, ["bedtime", ...args, ...guard]);
  toast(result.message || "Bedtime story started");
  await refreshStatus();
}

async function refreshBedtimeBanner() {
  const slot = $(".bedtime-slot", view);
  if (!slot || document.hidden || (mobile && !mobile.online)) return;
  const player = S.pid;
  const { show, book } = await rpc(player, ["bedtime", "prompt"]).catch(() => ({}));
  if (!slot.isConnected || S.pid !== player) return;
  slot.hidden = !show;
  if (!show) return;
  const key = JSON.stringify([book?.id, book?.title, S.me?.id]);
  if (slot.dataset.book === key) return;
  slot.dataset.book = key;
  const onBooks = location.hash.split("/")[1] === "books";
  const start = book && player ? h("button", { type: "button", class: "btn small", onclick: act(async (event) => {
    const button = event.currentTarget;
    button.disabled = true;
    try {
      await playBedtime(player, `album_id:${book.id}`);
    } finally { button.disabled = false; }
  }) }, svgIcon("play"), book.extend ? "Extend bedtime" : "Start bedtime book") : !onBooks
    ? h("a", { class: "btn small", href: "#/books" }, "Choose a bedtime book") : null;
  fill(slot, h("section", { class: "bedtime-banner", "aria-label": "Bedtime" },
    svgIcon("bed"),
    h("div", { class: "bedtime-copy" }, h("b", {}, book?.title || "Bedtime"),
      h("small", {}, book ? "Your bedtime book" : "Open an audiobook to make it your bedtime book.")),
    start));
}
setInterval(refreshBedtimeBanner, 30_000);
document.addEventListener("visibilitychange", refreshBedtimeBanner);
// Moving through history closes menus and dialogs, as leaving a page
// would. A dialog with unsaved changes asks first.
let lastHash = location.hash;
window.addEventListener("hashchange", async () => {
  const open = [...document.querySelectorAll("dialog[open]")].filter((dialog) =>
    location.hash !== RANDOM_GRID_HASH || !dialog.classList.contains("random-grid-dialog"));
  const top = open.filter((dialog) => !dialog.classList.contains("random-grid-dialog")).at(-1);
  // Back closes the dialog and stays on its page. (Only an entry that has
  // been visited has a key: a link out of a dialog goes where it says.)
  if (top && history.state?.k) {
    history.pushState(top.entry ?? {}, "", lastHash || "#/music");
    dismiss(top);
    return;
  }
  if (open.some((d) => d.dataset.dirty)) {
    const to = location.hash;
    history.pushState(top.entry ?? {}, "", lastHash || "#/music");
    if (!await ask("You have unsaved changes. Leave without saving them?", "Leave")) return;
    for (const d of open) delete d.dataset.dirty;
    location.hash = to;
    return;
  }
  for (const d of open) d.close();
  for (const p of document.querySelectorAll(":popover-open:not(#toast)")) p.hidePopover();
  const page = location.hash.split("/")[1];
  const nowHasBack = page === "now" && lastHash.split("/")[1] !== "now";
  const albumHasBack = page === "album";
  if (!history.state?.k && (nowHasBack || albumHasBack)) {
    // Only go Back when this entry was opened from another page in the app.
    history.replaceState({ ...history.state, k: randomId(), nowHasBack, albumHasBack }, "");
  }
  focusGridLauncher = lastHash === RANDOM_GRID_HASH && (!location.hash || page === "music")
    && !document.activeElement.closest(".side, .top");
  lastHash = location.hash;
  route();
});
function closeNowPlaying() {
  if (bedtimeMode.on) return;
  clearTimeout(searchTimer);
  if (history.state?.nowHasBack) history.back();
  else location.replace(mobile?.local ? "#/downloads" : "#/music");
}
document.addEventListener("keydown", (e) => {
  if (e.key !== "Escape" || e.repeat || e.isComposing || e.defaultPrevented || !view.classList.contains("now")) return;
  if (document.querySelector("dialog[open], :popover-open:not(#toast)")) return;
  e.preventDefault();
  closeNowPlaying();
});

// ---------------------------------------------------------------- shared pieces
// Navigation, transport and action buttons all use the same 24-unit sprite
// in index.html. Only reference symbols from the bundled set.
const ICONS = Object.fromEntries(Array.from(document.querySelectorAll("#icons symbol"), ({ id }) =>
  [id.slice("icon-".length), `<use href="#${id}"/>`]));
ICONS.pause = ICONS.pausePlayback;
ICONS.playList = ICONS.queue;
// The back button mirrors the arrow independently of its readable label.
ICONS.skip30 = '<path d="M20.5 4v5h-5M20.2 8.8a9 9 0 1 0 .5 6.1"/><text x="12" y="15.5" text-anchor="middle">30</text>';
function svgIcon(name) {
  const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("aria-hidden", "true");
  svg.setAttribute("class", `i-${name}`);
  svg.innerHTML = ICONS[name];
  return svg;
}
// Random albums: the sidebar (the drawer on phones) and the DJ panel's footer.
$("#side-random").addEventListener("click", () => openRandomGrid({ player: S.pid }));

// ---------------------------------------------------------------- DJ steering
// The top bar's DJ button shows whether DJ mode is on for this player's
// queue and opens a panel of everything steering its next suggestions, with
// ways to correct each. The corrections belong to the queue (`djsteer`).
var djPanel = null; // var: renderChip may run before this line does
function renderDjButton() {
  const b = $("#dj-btn");
  b.hidden = !S.pid;
  const on = S.status?.["playlist mode"] === "on";
  b.setAttribute("aria-pressed", String(on));
  b.title = on ? "DJ is on: see and steer what it plays next" : "DJ is off: turn it on, or see what would steer it";
  djPanel?.status(S.status);
}
$("#dj-btn").addEventListener("click", () => openDjPanel());

const DJ_MOODS = { energy: "Energy", danceable: "Danceable", relaxed: "Relaxed", happy: "Happy", sad: "Sad", acoustic: "Acoustic", electronic: "Electronic", aggressive: "Aggressive", instrumental: "Instrumental" };
const DJ_ENERGY = [[-2, "Much calmer"], [-1, "Calmer"], [0, "As picked"], [1, "Livelier"], [2, "Much livelier"]];

function openDjPanel() {
  const player = S.pid;
  if (!player) return toast("Choose a player first", true);
  djPanel?.dialog.close();
  const target = S.status?.sync_master || player;
  const editable = canEditPlayer(target);
  let data = null, busy = false, seen = null;
  const sub = h("p", { class: "dj-about" }, "Loading…");
  const sw = h("button", { class: "dj-switch", type: "button", "aria-label": "DJ", "aria-pressed": "false", disabled: !editable,
    onclick: act(async () => {
      await rpc(player, ["playlist", "mode", data?.on ? "off" : "on"]);
      await load();
      if (S.pid === player) await refreshStatus();
    }) }, "Off");
  const body = h("div", { class: "dlg-body" }, sub);
  const reset = h("button", { class: "btn quiet", type: "button", disabled: !editable, title: "Forget every correction below and every removed suggestion",
    onclick: act(() => steer("reset")) }, "Reset steering");
  const dialog = h("dialog", { class: "dlg dj-dlg", "aria-label": "DJ steering" },
    h("div", { class: "dlg-head" }, h("h2", {}, "DJ"), sw),
    body,
    h("div", { class: "dlg-foot" },
      h("button", { class: "btn quiet", type: "button", onclick: () => { dialog.close(); openRandomGrid({ player }); } }, svgIcon("dice"), " Random albums"),
      h("span", { class: "grow" }), reset,
      h("button", { class: "btn", type: "button", onclick: () => dialog.close() }, "Done")));
  const load = async () => render(await rpc(player, ["djsteer", "?"]));
  async function steer(action, tag) {
    if (busy) return;
    busy = true; body.inert = true;
    try { render(await rpc(player, ["djsteer", action, ...(tag ? [tag] : [])])); }
    finally { busy = false; body.inert = false; }
  }
  const btn = (label, action, tag, title) => h("button", { class: "dj-act", type: "button", title, disabled: !editable, onclick: act(() => steer(action, tag)) }, label);
  const trackRow = (t, { tag, off, action } = {}) => h("li", { class: off ? "off" : null },
    h("img", { src: `/music/${t.id}/cover_80.jpg${coverBust()}`, alt: "", loading: "lazy" }),
    h("span", { class: "t" }, h("b", {}, t.title), h("small", {}, tag ? h("span", { class: "tag" }, tag, " · ") : null, t.artist || "")),
    action);
  const section = (title, intro, ...kids) => h("section", { class: "dj-sec" }, h("h3", {}, title), intro ? h("p", {}, intro) : null, ...kids);

  function render(d) {
    if (d.error) throw new Error(d.error);
    data = d;
    seen = null;
    sw.setAttribute("aria-pressed", String(d.on));
    sw.textContent = d.on ? "On" : "Off";
    sub.textContent = d.on
      ? "When the queue runs out, it adds songs like the ones below."
      : "Off. Turn it on to keep music like this going when the queue runs out.";
    const pinned = new Set(d.pinned);
    const anchorsIntro = d.from === "requests" ? "The songs you chose for this queue. The latest counts most."
      : d.from === "recent" ? "Nothing you chose is left to follow, so it follows the end of the queue. Pin a suggestion below to steer from it."
      : "Play something and the DJ follows it.";
    const anchors = section("Steering from", anchorsIntro,
      h("ul", { class: "dj-tracks" },
        d.anchors.map((t) => trackRow(t, d.from !== "requests" ? {} : pinned.has(t.id)
          ? { tag: "Pinned", action: btn("Unpin", "unpin", `track_id:${t.id}`, "Stop steering from this suggestion") }
          : { action: btn("Don’t follow", "drop", `track_id:${t.id}`, "Keep this song in the queue but stop steering from it") })),
        d.dropped.map((t) => trackRow(t, { tag: "Not followed", off: true, action: btn("Follow", "restore", `track_id:${t.id}`, "Steer from this song again") }))));
    const suggestions = d.suggestions.length ? section("Its recent suggestions", "Pin one you like and the DJ steers from it as if you’d chosen it.",
      h("ul", { class: "dj-tracks" }, d.suggestions.map((t) => trackRow(t, { action: btn("Pin", "pin", `track_id:${t.id}`, "Steer from this song") })))) : null;

    const chip = (g, kind) => h("span", { class: `dj-chip ${kind}` }, kind === "prefer" ? "+ " : "", g.name,
      kind === "from"
        ? [h("button", { type: "button", title: `More ${g.name}`, "aria-label": `More ${g.name}`, disabled: !editable, onclick: act(() => steer("prefer", `genre_id:${g.id}`)) }, svgIcon("add")),
           h("button", { type: "button", title: `Keep ${g.name} out`, "aria-label": `Keep ${g.name} out`, disabled: !editable, onclick: act(() => steer("avoid", `genre_id:${g.id}`)) }, svgIcon("close"))]
        : h("button", { type: "button", title: "Undo", "aria-label": `Stop steering ${kind === "prefer" ? "towards" : "away from"} ${g.name}`, disabled: !editable, onclick: act(() => steer("unsteer", `genre_id:${g.id}`)) }, svgIcon("undo")));
    const listId = `dj-genres-${Math.random().toString(36).slice(2)}`;
    const input = h("input", { type: "text", list: listId, placeholder: "Add a genre", "aria-label": "Genre", disabled: !editable });
    const pick = (kind) => act(async () => {
      const name = input.value.trim().toLowerCase();
      const g = d.all_genres.find((x) => x.name.toLowerCase() === name);
      if (!g) throw new Error(name ? "Choose a genre from the list" : "Type a genre first");
      await steer(kind, `genre_id:${g.id}`);
    });
    const fromSongs = d.genres.filter((g) => !d.prefer.some((p) => p.id === g.id));
    const genres = section("Genres", "Songs in these genres score higher. + leans further towards one, ✕ keeps one out.",
      h("div", { class: "dj-chips" },
        fromSongs.map((g) => chip(g, "from")), d.prefer.map((g) => chip(g, "prefer")), d.avoid.map((g) => chip(g, "avoid")),
        !d.genres.length && !d.prefer.length && !d.avoid.length ? h("span", { class: "muted" }, "No genres yet.") : null),
      h("form", { class: "dj-add", onsubmit: (e) => { e.preventDefault(); pick("prefer")(); } },
        input, h("datalist", { id: listId }, d.all_genres.map((g) => h("option", { value: g.name }))),
        h("button", { class: "dj-act", type: "submit", disabled: !editable }, "More"),
        h("button", { class: "dj-act", type: "button", disabled: !editable, onclick: pick("avoid") }, "Keep out")));

    const similar = d.similar?.length ? section("Similar artists", "Songs by artists like the ones it follows score higher. The closest here:",
      h("div", { class: "dj-chips" }, d.similar.map((a) => h("a", { class: "chip", href: `#/artist/${a.id}`, onclick: () => dialog.close() }, a.name)))) : null;

    const analysed = d.energy != null;
    const energy = section("Energy", analysed
      ? `Your picks average ${Math.round(d.energy * 100)}% energy. Nudge the DJ calmer or livelier.`
      : "Needs audio analysis of these songs (Settings › Library › Analyse audio) to steer by energy and mood.",
      h("div", { class: "dj-energy", role: "group", "aria-label": "Energy" }, DJ_ENERGY.map(([v, label]) =>
        h("button", { type: "button", "aria-pressed": String(d.nudge === v), disabled: !editable || !analysed,
          onclick: act(() => steer("energy", `value:${v}`)) }, label))),
      Object.keys(d.target).length ? h("div", { class: "dj-bars", "aria-label": "The sound it aims for" },
        Object.entries(DJ_MOODS).filter(([k]) => d.target[k] != null).map(([k, label]) =>
          [h("span", {}, label), h("i", { style: `--v:${Math.round(d.target[k] * 100)}%`, title: `${Math.round(d.target[k] * 100)}%` })])) : null);

    const rejected = d.rejected.length ? section("Removed suggestions", "It won’t play these again in this queue, and avoids songs that sound like the latest five.",
      h("ul", { class: "dj-tracks" }, d.rejected.map((t) => trackRow(t, { off: true, action: btn("Allow", "forgive", `track_id:${t.id}`, "Let the DJ choose this again") }))),
      d.rejected.length > 1 ? h("button", { class: "dj-act dj-more", type: "button", disabled: !editable, onclick: act(() => steer("forgive")) }, "Allow them all") : null) : null;

    const also = [
      d.year ? `Leans towards music from within seven years of ${d.year}, the year of the song it follows most.` : null,
      d.held_artists.length ? `Holds back artists already near the end of the queue, for variety: ${d.held_artists.slice(0, 6).join(", ")}${d.held_artists.length > 6 ? "…" : ""}.` : null,
      "Never repeats a song already in the queue, and skips audiobooks.",
      d.clean ? "No explicit songs: Baby mode or a parental rule is on." : null,
      d.restricted ? "Only music this player’s rules allow." : null,
    ].filter(Boolean);
    const rules = section("Also", null, h("ul", { class: "muted" }, also.map((x) => h("li", {}, x))));
    fill(body, sub, editable ? null : h("p", { class: "muted" }, "An admin has locked this player’s settings, so you can see the steering but not change it."),
      anchors, suggestions, genres, similar, energy, rejected, rules);
  }
  djPanel = {
    dialog,
    // Queue changes (a new song, a removed suggestion) change the steering.
    status(st) {
      if (!st || busy || S.pid !== player) return;
      const key = `${st.queue_revision}|${st.playlist_timestamp}|${st["playlist mode"]}`;
      if (seen == null) { seen = key; return; }
      if (key !== seen) { seen = key; load().catch(() => {}); }
    },
  };
  dialog.addEventListener("close", () => { dialog.remove(); if (djPanel?.dialog === dialog) djPanel = null; $("#dj-btn").setAttribute("aria-expanded", "false"); });
  showDialog(dialog);
  $("#dj-btn").setAttribute("aria-expanded", "true");
  load().catch((e) => { fill(body, h("p", { class: "muted" }, e.message)); });
}
// Play / play next / add-to-queue buttons laid over a tile's artwork.
function bookAction(id, title, label) {
  return h("div", { class: "tile-acts" }, h("button", { class: "ta main", title: label, "aria-label": `${label}: ${title}`,
    onclick: () => play([`album_id:${id}`, "book:1"]) }, svgIcon("play")));
}
function albumTile(a, href) {
  return albumCollection(a, h("div", { class: "tile" },
    h("a", { class: "tile-link", href: typeof href === "string" ? href : `#/album/${a.id}`, title: [a.album, a.artist].filter(Boolean).join(" · ") },
      h("span", { class: "art" }, h("img", { loading: "lazy", alt: "", src: cover(a.artwork_track_id), srcset: coverSrcset(a.artwork_track_id), sizes: TILE_SIZES })),
      h("b", {}, a.album)),
    h("small", {}, a.explicit ? [albumExplicitMark(a), " "] : null,
      a.artist)));
}
// Follow the same next-volume suggestion on the shelf and the series page.
function seriesChoice(se, prog) {
  return se.books.find((b) => prog[b.album_id]?.next_in_series === se.name)
    || se.books.find((b) => prog[b.album_id]?.position_ms) || se.books[0];
}
function seriesTile(se, prog) {
  const cur = seriesChoice(se, prog);
  const artwork = cur.artwork_track_id ?? se.books.find((b) => b.artwork_track_id != null)?.artwork_track_id;
  const p = prog[cur.album_id];
  const part = cur.part ? `Book ${cur.part}` : cur.title;
  const note = p?.next_in_series ? `Up next · ${part}` : p ? `${part} under way` : catalogueCount(se.count, "book");
  // Its menu is for the book that its play button starts.
  return bookCollection({ ...cur, position_ms: p?.position_ms }, h("div", { class: "tile series-tile" },
    h("a", { class: "tile-link", href: `#/series/${enc(se.name)}` },
      h("span", { class: "art" }, h("img", { loading: "lazy", alt: "", src: cover(artwork), srcset: coverSrcset(artwork), sizes: TILE_SIZES }),
        p?.position_ms ? h("span", { class: "art-meter" }, h("span", { style: `width:${Math.min(100, (100 * (p.position_ms || 0)) / (p.duration_ms || 1))}%` })) : null),
      h("b", {}, se.name), h("small", {}, note)),
    bookAction(cur.album_id, cur.title, p?.position_ms ? "Continue" : "Play")));
}
// Christmas: the albums, the stray songs, and two ways to just put it on.
async function christmasView() {
  const P = S.pid;
  const x = await rpc(P, ["christmas"]);
  if (!x.count) return empty("No Christmas music found", "Songs show up here when their genre is Christmas or Holiday, their album is called Christmas, or the title is a carol.");
  const go = (mode, msg) => act(async () => {
    const guard = await playbackGuard(P);
    if (!guard) return;
    await rpc(P, ["christmas", "play", ...guard, `mode:${mode}`]);
    toast(S.status?.keep_queue && S.status?.playlist_tracks ? "Queue protected: added the mix to the end" : msg);
    await refreshStatus();
  });
  const songs = x.titles_loop || [];
  return h("div", { class: "christmas" },
    h("header", { class: "head christmas-head" },
      h("h1", {}, "Christmas!"),
      h("span", { class: "muted" }, `${x.albums_loop.length} albums and ${x.count} songs`),
      h("div", { class: "bar-row" },
        h("button", { class: "btn", onclick: go("best", "Playing the best of Christmas") }, "Best of Christmas"),
        h("button", { class: "btn quiet", onclick: go("mix", "Playing a Christmas mix") }, "Christmas mix"))),
    h("div", { class: "grid" }, x.albums_loop.map((a) => albumTile(a))),
    songs.length ? [h("h2", {}, "Christmas songs on other albums"),
      trackList(songs, (t, i) => play([`track_id:${songs.map(s => s.id).join(",")}`, `play_index:${i}`, "source:Christmas"]), { meta: true, numbers: false })] : null);
}
// ---------------------------------------------------------------- tours
// Listening Guides use the original Tours routes. Play entries
// from the library in order, with the story of each one on Now Playing.
const paras = (text) => String(text || "").split(/\n{2,}/).map((t) => t.trim()).filter(Boolean).map((t) => h("p", {}, t));
const tourCover = (t, size = 600) => t.cover ? t.cover.url : t.cover_track != null ? cover(t.cover_track, size) : "/imageproxy/none";
function tourFigure(im, cls = "tour-fig") {
  return h("figure", { class: cls },
    h("img", { src: im.url, alt: im.caption || "", loading: "lazy" }),
    h("figcaption", {}, im.caption ? h("span", {}, im.caption) : null,
      im.credit || im.licence ? h("small", {}, im.link ? h("a", { href: im.link, target: "_blank", rel: "noopener" }, ["Photo: ", im.credit, im.licence ? `, ${im.licence}` : ""])
        : ["Photo: ", im.credit, im.licence ? `, ${im.licence}` : ""]) : null));
}
// A matched song shows the library's title, so tags written as "the cure" stay that way.
const songTitle = (st) => (st.kind !== "album" && st.track?.title) || st.song.title;
const songLine = (st) => `${songTitle(st)} · ${st.song.artist}`;
async function refreshTourNavigation() {
  const r = await api("GET", "/api/tours").catch(() => null);
  S.toursOn = !!r?.enabled;
  document.querySelectorAll('.side-music a[href="#/guides"], .music-shortcuts a[href="#/guides"]').forEach((a) => (a.hidden = !S.toursOn));
  setSection(currentSection);
  return r;
}
// Which guides each album is in. One request covers the whole library: covers
// already on the page get their marks when it arrives, and none wait for it.
let albumGuides = { guides: [], albums: {} };
const albumMentions = (id) => (albumGuides.albums[id] || []).map((m) => ({ ...m, guide: albumGuides.guides[m.guide] }));
function mentionText({ guide, rank, song, songs }) {
  // A guide with separate countdowns has a number one in each.
  const mixed = guide.albums > 0 && guide.albums < guide.total;
  if (!song) return [rank ? `No. ${rank}${mixed ? " album" : ""} in ` : "In the guide ", guide.title];
  if (songs > 1) return [`${songs} of its songs are in the guide `, guide.title];
  return [rank ? `“${song}” is ${mixed ? "the " : ""}No. ${rank}${mixed ? " song" : ""} in ` : `“${song}” is in the guide `, guide.title];
}
function markAlbum(el) {
  el.querySelector(".guide-mark")?.remove();
  const whole = albumMentions(el.dataset.album).filter((m) => !m.song);
  if (!whole.length) return;
  const label = whole.map((m) => mentionText(m).join("")).join("\n");
  $("img", el).after(h("span", { class: "guide-mark", role: "img", title: label, "aria-label": label.replaceAll("\n", ". ") },
    svgIcon(whole[0].rank ? "award" : "tours")));
}
// The album page: its places in ranked guides under the title, then the rest.
function fillAlbumGuides(el) {
  const awards = el.classList.contains("album-awards");
  const isAward = (m) => !!m.rank && !m.song;
  fill(el, albumMentions(el.dataset.guidesFor).filter((m) => isAward(m) === awards).map((m) => {
    const [before, title] = mentionText(m);
    return h("p", {}, svgIcon(awards ? "award" : "tours"),
      h("span", {}, before, h("a", { href: guidePath(m.guide.id, "all", "", m.n, m.n) }, title)));
  }));
}
function albumGuideLinks(id, cls) {
  const el = h("div", { class: cls, "data-guides-for": id });
  fillAlbumGuides(el);
  return el;
}
let guidesAsked = 0;
async function refreshAlbumGuides() {
  const ask = ++guidesAsked;
  const r = await api("GET", "/api/tours/albums").catch(() => null);
  if (!r?.albums || ask !== guidesAsked) return;
  albumGuides = r;
  document.querySelectorAll("[data-album]").forEach(markAlbum);
  document.querySelectorAll("[data-guides-for]").forEach(fillAlbumGuides);
}
function guideCount(t) {
  const albums = t.albums || 0, songs = t.total - albums;
  return [albums && `${albums} album${albums === 1 ? "" : "s"}`, songs && `${songs} song${songs === 1 ? "" : "s"}`].filter(Boolean).join(" · ");
}
function guideImport() {
  const path = "/api/guides/import";
  const url = h("input", { type: "url", placeholder: "Paste an article URL", "aria-label": "Article URL", required: true });
  const kind = h("select", { "aria-label": "List type" }, ...[["", "Auto-detect"], ["album", "Albums"], ["song", "Songs"]]
    .map(([value, label]) => h("option", { value }, label)));
  const artwork = h("input", { type: "checkbox", checked: true });
  const submit = h("button", { class: "btn", type: "submit" }, "Import");
  const status = h("div", { role: "status", class: "muted" });
  // Closing the dialog leaves an import running; its button says so.
  const watch = async (job) => {
    submit.disabled = true;
    label.textContent = "Importing…";
    try {
      while (open.isConnected) {
        const p = await api("GET", `${path}?job=${enc(job)}`);
        if (p.error) throw new Error(p.error);
        if (!p.running) {
          const r = p.result;
          toast(`Saved ${r.total} entries and ${r.images} images`);
          if (open.isConnected) route();
          return;
        }
        status.textContent = p.pictures_total ? `Saving artwork · ${p.pictures_checked} of ${p.pictures_total}` : `Reading article · ${p.entries} entries`;
        await new Promise(resolve => setTimeout(resolve, 1400));
      }
    } catch (e) { status.textContent = e.message; if (!dialog.open) toast(e.message, true); }
    finally { submit.disabled = false; label.textContent = "Import"; }
  };
  const form = h("form", { class: "bar-row", onsubmit: act(async e => {
    e.preventDefault();
    submit.disabled = true;
    status.textContent = "Reading article…";
    try {
      const r = await api("POST", path, { url: url.value.trim(), kind: kind.value || undefined, images: artwork.checked });
      if (r.error) throw new Error(r.error);
      dialog.close();
      toast("Importing the guide…");
      await watch(r.job);
    } catch (e) { status.textContent = e.message; submit.disabled = false; }
  }) }, url, kind, h("label", {}, artwork, " Save artwork"), submit);
  const file = h("label", { class: "btn quiet tour-add" }, svgIcon("add"), "Open guide file",
    h("input", { type: "file", accept: ".json,application/json", hidden: true, onchange: act(async (e) => {
      const file = e.target.files[0]; if (!file) return;
      const res = await webFetch("/api/tours", { method: "POST", headers: { "content-type": "application/json" }, body: file });
      const j = await res.json().catch(() => ({}));
      if (!res.ok) throw new Error(j.error || "Invalid guide");
      toast("Guide added"); location.hash = `#/guide/${j.id}`;
    }) }));
  const dialog = h("dialog", { class: "dlg guide-import", "aria-label": "Import a guide" },
    h("div", { class: "dlg-head" }, h("h2", {}, "Import a guide")),
    h("div", { class: "dlg-body" }, form,
      h("div", { class: "bar-row" }, file, h("small", { class: "muted" }, "Accepts guide and legacy tour JSON files."))),
    h("div", { class: "dlg-foot" }, status, h("button", { class: "btn quiet", type: "button", onclick: () => dialog.close() }, "Close")));
  const label = h("span", {}, "Import");
  const open = h("button", { class: "btn quiet tour-add guide-import-open", type: "button", "aria-haspopup": "dialog",
    onclick: () => showDialog(dialog) }, svgIcon("add"), label);
  api("GET", path).then(p => {
    if (p?.running && !submit.disabled) watch(p.job);
  }).catch(() => {});
  return open;
}
async function toursView() {
  const r = await refreshTourNavigation();
  if (!r?.enabled) return empty("Listening Guides are switched off", "Enable Listening Guides in Settings → Plugins.");
  return h("div", { class: "tours" },
    h("header", { class: "head" }, h("h1", {}, "Listening Guides"), S.admin ? guideImport() : null),
    h("p", { class: "muted tours-lede" }, "Play a whole list, explore one album or read the story behind a song."),
    r.tours.length ? h("div", { class: "tour-grid" }, r.tours.map((t) => h("a", { class: "tour-card", href: `#/guide/${enc(t.id)}` },
      h("img", { src: tourCover(t), alt: "", loading: "lazy" }),
      h("div", { class: "tour-card-text" },
        h("b", {}, t.title), h("span", { class: "tour-sub" }, t.subtitle || t.author),
        t.summary ? h("p", {}, t.summary) : null,
        h("small", {}, guideCount(t), " · ", h("span", { class: t.have < t.total ? "tour-missing" : "" }, `${t.have} in library`))))))
      : empty("No guides yet", "Imported lists appear here."));
}
function guideArticle(t, st) {
  const { artist, title, album } = st.song, isAlbum = st.kind === "album";
  const play = single => act(() => startTour(t, st.n, single));
  const actions = st.track ? [
    h("button", { class: "mini", type: "button", "aria-label": `Play ${title}`, onclick: play(true) },
      svgIcon("play"), isAlbum ? "Play album" : "Play song"),
    h("button", { class: "mini", type: "button", "aria-label": `Play guide from ${title}`, onclick: play(false) },
      svgIcon("playList"), "Play from here")]
    : isAlbum ? pluginActions("album.missing", { artist, album: title, year: st.subtitle?.match(/\b\d{4}\b/)?.[0] || "" }, true)
      : pluginActions("top_track.missing", { artist, title, album: album || "" }, true);
  const label = st.title || songTitle(st);
  const art = st.images[0] || (st.track ? { url: cover(st.track.id, 600), caption: "" } : null);
  const artists = (st.artists || [{ name: artist }]).map(p => p.id != null ? h("a", { href: `#/artist/${p.id}` }, p.name) : p.name);
  const from = !isAlbum && st.track?.album ? [" - ", h("a", { href: `#/album/${st.track.album_id}` }, st.track.album)] : null;
  const credit = [st.detour && "Detour", st.title && songTitle(st), [artists, from], st.subtitle].filter(Boolean)
    .flatMap((part, i) => i ? [" · ", part] : [part]);
  return h("article", { class: "guide-entry" },
    art ? tourFigure(art, "guide-art") : null,
    h("header", { class: "guide-title" },
      h("h3", {}, h("span", { class: "guide-rank" }, `${st.rank ?? st.n + 1}.`),
        st.track?.album_id ? h("a", { href: `#/album/${st.track.album_id}` }, label) : h("span", {}, label)),
      h("p", {}, credit)),
    h("div", { class: "guide-prose" },
      paras(st.text),
      st.quote ? h("blockquote", {}, h("p", {}, st.quote.text), st.quote.by ? h("cite", {}, st.quote.by) : null) : null,
      st.images.slice(1).map(im => tourFigure(im, "guide-photo")),
      h("footer", { class: "guide-actions" },
        st.track ? null : h("span", { class: "muted" }, "Not in library"), actions,
        st.url ? h("a", { href: st.url, target: "_blank", rel: "noopener" }, "Original article ↗") : null)));
}

// Filtering and play-from-here use the complete guide, including offscreen entries.
const GUIDE_PAGE_SIZE = 25;
function guideResults(stops, query, filter) {
  const words = query.trim().toLowerCase().split(/\s+/).filter(Boolean);
  const matches = stops.filter(st => {
    if (filter !== "all" && filter !== (st.track ? "have" : "missing") && filter !== st.kind) return false;
    if (!words.length) return true;
    const key = `${songLine(st)} ${st.song.title} ${st.track?.album || ""} ${st.title} ${st.rank ?? ""} ${st.subtitle || ""}`.toLowerCase();
    return words.every(w => key.includes(w));
  });
  const ranges = [];
  const number = st => st.rank ?? st.n + 1;
  for (let i = 0; i < matches.length; i += GUIDE_PAGE_SIZE) {
    const last = Math.min(i + GUIDE_PAGE_SIZE, matches.length) - 1;
    const label = i === last ? number(matches[i]) : `${number(matches[i])}–${number(matches[last])}`;
    ranges.push(label);
  }
  return { ranges, entries: matches };
}

// Page numbers are landmarks in a continuous article. Entry numbers use
// the original order, since two sections can both have a number one.
function guidePosition(hash) {
  const [path, query] = hash.split("?");
  const params = new URLSearchParams(query);
  const page = Number(path.match(/\/page\/(\d+)$/)?.[1]) || 0;
  return { page, entry: Number(params.get("entry")), filter: params.get("filter") || "all", query: params.get("q") || "" };
}
function guidePath(id, filter, query, index, entry) {
  const base = `#/guide/${enc(id)}`;
  if (index < 0 && filter === "all" && !query) return base;
  const params = new URLSearchParams();
  if (index >= 0) params.set("entry", entry + 1);
  if (filter !== "all") params.set("filter", filter);
  if (query) params.set("q", query);
  return `${base}/page/${1 + Math.floor(Math.max(0, index) / GUIDE_PAGE_SIZE)}?${params}`;
}
function guideStart(entries, page, entry) {
  const start = Math.max(0, Math.min(Math.ceil(entries.length / GUIDE_PAGE_SIZE), page) - 1) * GUIDE_PAGE_SIZE;
  const exact = entries.findIndex(st => st.n + 1 === entry);
  return exact >= start && exact < start + GUIDE_PAGE_SIZE ? exact : start;
}

// Find the last entry starting above a point without measuring the entire guide.
function guideIndex(slots, y) {
  let lo = 0, hi = slots.length;
  while (lo < hi) {
    const mid = (lo + hi) >>> 1;
    if (slots[mid].getBoundingClientRect().top <= y) lo = mid + 1;
    else hi = mid;
  }
  return lo - 1;
}

function guideEntries(t) {
  const state = guidePosition(location.hash);
  const long = t.total > GUIDE_PAGE_SIZE;
  const search = h("input", { type: "search", placeholder: "Artist, title or rank", "aria-label": "Search this guide", value: state.query });
  const choices = [["all", "All"], ["have", "In library"], ["missing", "Missing"]];
  if (t.albums && t.albums < t.total) choices.push(["album", "Albums"], ["song", "Songs"]);
  const filter = h("select", { "aria-label": "Show entries" }, choices.map(([value, label]) => h("option", { value, selected: state.filter === value }, label)));
  const count = h("small", { class: "muted", role: "status" });
  const picker = h("select", { "aria-label": "Jump to a range" });
  const auto = h("button", { type: "button", class: "btn quiet", hidden: !long, "aria-pressed": "false" }, "Auto-scroll");
  const tools = h("div", { class: "guide-filter" }, search, filter, picker, auto, count);
  const articles = h("div", { class: "guide-articles" });
  const reader = h("section", { class: "guide-reader", "aria-label": "Guide entries", tabindex: "-1" }, tools, articles);
  const mounted = new Set();
  let entries = [], slots = [], anchor = null, frame = 0, urlTimer = 0;
  const line = () => view.getBoundingClientRect().top + tools.offsetHeight;

  function rebuild() {
    anchor = null;
    mounted.clear();
    const result = guideResults(t.stops, search.value, filter.value);
    entries = result.entries;
    count.textContent = entries.length === t.total ? guideCount(t) : `${entries.length} of ${t.total}`;
    picker.hidden = result.ranges.length <= 1;
    fill(picker, result.ranges.map((r, i) => h("option", { value: i }, r)));
    slots = entries.map(() => h("div", { class: "guide-slot" }));
    fill(articles, slots.length ? slots : empty("No matching entries", "Try a different artist, title or filter."));
  }

  // Keep a few reviews on either side of the viewport. Empty slots remember
  // their measured height, so scrolling backwards and dragging the thumb work.
  function render(first, last) {
    const small = slots.length <= GUIDE_PAGE_SIZE;
    const lo = small ? 0 : Math.max(0, first - 4);
    const hi = small ? slots.length : Math.min(slots.length, last + 5);
    const leaving = [];
    for (const i of mounted) {
      if ((i < lo || i >= hi) && !slots[i].contains(document.activeElement)) {
        leaving.push([i, slots[i].getBoundingClientRect().height]);
      }
    }
    for (const [i, height] of leaving) {
      slots[i].style.height = `${height}px`;
      slots[i].replaceChildren();
      mounted.delete(i);
    }
    for (let i = lo; i < hi; i++) {
      if (mounted.has(i)) continue;
      const st = entries[i];
      const heading = st.section && st.section !== entries[i - 1]?.section;
      const intro = heading && t.stops.find(s => s.section === st.section) === st && t.section_intros?.[st.section];
      slots[i].style.height = "";
      fill(slots[i], heading ? h("header", { class: "guide-section" }, h("h2", {}, st.section), intro ? paras(intro) : null) : null,
        guideArticle(t, st));
      mounted.add(i);
    }
  }

  // replaceState keeps Back useful and avoids a hashchange and guide refetch.
  function publish() {
    urlTimer = 0;
    if (!reader.isConnected || location.hash !== lastHash || routing) return;
    const index = long && anchor ? anchor.index : -1;
    const hash = guidePath(t.id, filter.value, search.value, index, entries[index]?.n);
    if (hash === location.hash) return;
    history.replaceState(history.state, "", hash);
    lastHash = location.hash;
    saveScroll();
  }
  function sync() {
    frame = 0;
    if (!reader.isConnected || location.hash !== lastHash || routing) return;
    const y = line();
    const bottom = view.getBoundingClientRect().bottom;
    const first = guideIndex(slots, y + 1);
    const last = guideIndex(slots, bottom);
    const slot = slots[first];
    const before = slot?.getBoundingClientRect();
    const atEnd = view.scrollHeight - view.scrollTop - view.clientHeight < 2;
    render(Math.max(0, first), Math.max(0, last));
    // Mounting an unseen review above us replaces an estimate. Compensate
    // before paint, including a thumb jump into a previously empty slot.
    if (before) {
      const after = slot.getBoundingClientRect();
      const fraction = Math.max(0, Math.min(1, (y - before.top) / before.height));
      const delta = after.top - before.top + fraction * (after.height - before.height);
      if (atEnd) view.scrollTop = view.scrollHeight;
      else if (Math.abs(delta) > .5) view.scrollTop += delta;
    }
    const index = atEnd && first >= 0 ? slots.length - 1 : first;
    const previous = anchor?.index;
    anchor = index < 0 ? null : { index, entry: entries[index].n + 1, offset: y - slots[index].getBoundingClientRect().top, top: view.scrollTop };
    const page = Math.max(0, Math.floor(index / GUIDE_PAGE_SIZE));
    if (picker.selectedIndex !== page) picker.selectedIndex = page;
    if (long && previous !== anchor?.index && !urlTimer) urlTimer = setTimeout(publish, 150);
    saveScroll();
  }
  function schedule() {
    if (!frame) frame = requestAnimationFrame(sync);
  }
  function go(index, offset = 0) {
    anchor = null;
    render(index, index + 1);
    const slot = slots[index];
    view.scrollTop += slot ? slot.getBoundingClientRect().top - line() + offset
      : reader.getBoundingClientRect().top - view.getBoundingClientRect().top;
    cancelAnimationFrame(frame);
    sync();
    clearTimeout(urlTimer);
    publish();
  }

  const resize = new ResizeObserver(() => {
    if (!reader.isConnected) return;
    // A font, plugin button or lead image can settle after the initial jump.
    if (anchor && view.scrollTop === anchor.top) {
      const rect = slots[anchor.index].getBoundingClientRect();
      const offset = anchor.index === slots.length - 1 ? anchor.offset : Math.min(anchor.offset, rect.height - 1);
      const delta = rect.top - line() + offset;
      if (Math.abs(delta) > .5) view.scrollTop += delta;
    }
    schedule();
  });
  let motion = 0;
  function stop() {
    cancelAnimationFrame(motion);
    motion = 0;
    auto.textContent = "Auto-scroll";
    auto.setAttribute("aria-pressed", "false");
  }
  auto.onclick = () => {
    if (motion) return stop();
    auto.textContent = "Pause";
    auto.setAttribute("aria-pressed", "true");
    let then = performance.now(), pixels = 0;
    const step = now => {
      if (document.hidden || !reader.isConnected || view.scrollTop + view.clientHeight >= view.scrollHeight - 1) return stop();
      pixels += Math.min(80, now - then) * .025;
      then = now;
      if (pixels >= 1) { view.scrollTop += Math.floor(pixels); pixels %= 1; }
      motion = requestAnimationFrame(step);
    };
    motion = requestAnimationFrame(step);
  };
  search.oninput = filter.onchange = () => { stop(); rebuild(); go(0); };
  picker.onchange = () => { stop(); go(picker.selectedIndex * GUIDE_PAGE_SIZE); };
  const lifetime = new AbortController();
  reader.reading = {
    schedule,
    get anchor() { return anchor; },
    mount(saved) {
      rebuild();
      // A reload during continuous scrolling can have a newer URL than
      // the debounced scroll memory. Only restore offsets for this link.
      const pos = saved?.guide?.hash === location.hash ? saved.guide : null;
      const index = pos?.entry ? entries.findIndex(st => st.n + 1 === pos.entry) : -1;
      if (index >= 0) go(index, pos.offset);
      else if (state.page && !pos) go(guideStart(entries, state.page, state.entry));
      else { view.scrollTop = pos ? saved.view : 0; sync(); }
      resize.observe(reader.parentElement);
      resize.observe(tools);
      resize.observe(view);
      const options = { signal: lifetime.signal, passive: true };
      for (const type of ["wheel", "pointerdown", "keydown", "visibilitychange"]) {
        document.addEventListener(type, e => {
          const toggle = e.target === auto && (type === "pointerdown" || e.key === "Enter" || e.key === " ");
          if (motion && !toggle) stop();
        }, options);
      }
    },
    destroy() {
      lifetime.abort();
      stop();
      resize.disconnect();
      cancelAnimationFrame(frame);
      clearTimeout(urlTimer);
    },
  };
  return reader;
}

async function tourView(id) {
  const t = await api("GET", `/api/tours/${enc(id)}`);
  if (t.error) return empty("No such guide", t.error);
  const reader = guideEntries(t);
  const jump = () => { reader.focus({ preventScroll: true }); reader.scrollIntoView({ block: "start" }); };
  const art = t.cover && t.has_cover !== false ? tourFigure(t.cover, "tour-hero-art") : null;
  return h("article", { class: "tour-page" },
    h("header", { class: "tour-hero" },
      h("div", { class: "tour-hero-text" },
        h("a", { class: "eyebrow", href: "#/guides" }, "Listening Guides"),
        h("h1", {}, t.title),
        t.summary ? h("p", { class: "tour-summary" }, t.summary) : null,
        h("p", { class: "tour-sub" }, [t.author, t.subtitle].filter(Boolean).join(" · "))),
      art),
    h("div", { class: "guide-tools bar-row" },
      t.have ? h("button", { class: "btn", type: "button", onclick: act(() => startTour(t)) }, svgIcon("play"), "Play guide") : null,
      h("button", { class: "btn quiet", type: "button", onclick: jump }, guideCount(t), " ↓"),
      h("span", { class: "muted" }, `${t.have} in library`, t.minutes ? ` · ${t.minutes >= 120 ? Math.round(t.minutes / 60) + " hr" : t.minutes + " min"}` : "")),
    t.intro ? h("section", { class: "tour-intro" }, paras(t.intro)) : null,
    reader,
    t.outro ? h("section", { class: "guide-outro" }, paras(t.outro)) : null,
    tourSources(t));
}
function tourSources(t) {
  if (!t.sources?.length && !t.licence) return null;
  return h("footer", { class: "tour-sources" },
    t.sources?.length ? [h("h3", {}, "Sources"), h("ul", {}, t.sources.map((src) => h("li", {}, h("a", { href: src.url, target: "_blank", rel: "noopener" }, src.title))))] : null,
    t.licence ? h("p", { class: "muted" }, t.licence) : null);
}
// Missing songs are skipped, after saying which.
async function startTour(t, from = 0, single = false) {
  if (!S.pid) { toast("Choose a player first"); return; }
  const missing = single ? [] : t.stops.slice(from).filter((st) => !st.track);
  if (missing.length && !await new Promise((resolve) => {
    const dialog = h("dialog", { class: "dlg", "aria-label": "Missing entries" },
      h("div", { class: "dlg-head" }, h("h2", {}, `Skip ${missing.length} missing ${missing.length === 1 ? 'entry' : 'entries'}?`),
        h("small", { class: "muted" }, "Only music in your library will play.")),
      h("div", { class: "dlg-body" }, h("ul", { class: "tour-missing-list" }, missing.map((st) => h("li", {}, songLine(st))))),
      h("div", { class: "dlg-foot" },
        h("button", { class: "btn quiet", type: "button", onclick: () => { dialog.close(); resolve(false); } }, "Cancel"),
        h("button", { class: "btn", type: "button", onclick: () => { dialog.close(); resolve(true); } }, "Carry on")));
    dialog.addEventListener("close", () => { dialog.remove(); resolve(false); });
    showDialog(dialog);
  })) return;
  const player = S.pid, guard = await playbackGuard(player);
  if (!guard) return;
  const r = await api("POST", `/api/tours/${enc(t.id)}/play`, { player, from, single, revision: guard[0].slice("queue_revision:".length) });
  if (!r.ok) throw new Error(r.error || "Couldn't start the guide");
  toast(`Playing ${single ? songTitle(t.stops[from]) : t.title}`);
  await refreshStatus();
}
// The current guide entry, in the lyrics' place.
async function tourNow(cur) {
  if (!S.toursOn || !S.pid || !cur || Number(cur.id) < 0) return null;
  const index = S.status?.playlist_cur_index;
  const key = `${S.pid}|${cur.id}|${index}|${S.tourGen || 0}`;
  if (S.tourNow?.key !== key) S.tourNow = { key, data: api("GET", `/api/tours/now?player=${enc(S.pid)}&track=${enc(cur.id)}${index >= 0 ? `&index=${index}` : ""}`).catch(() => null) };
  return S.tourNow.data;
}
function renderTourStop(box, r) {
  const st = r.stop, t = r.tour;
  box.className = "lyrics plain tour-stop";
  box.scrollTop = 0;
  box.replaceChildren(...[
    h("div", { class: "tour-bar" },
      h("a", { href: `#/guide/${enc(t.id)}` }, t.title), h("span", { class: "muted" }, `${r.position} of ${t.queued}`),
      h("button", { class: "btn quiet tour-end", type: "button", onclick: act(async () => {
        await api("POST", "/api/tours/stop", { player: S.pid });
      }) }, "End guide")),
    st.intro ? h("div", { class: "tour-intro" }, paras(st.intro)) : null,
    h("h2", {}, st.rank ? `${st.rank}. ` : "", st.title || songTitle(st)),
    st.detour ? h("p", { class: "tour-detour" }, `A detour: ${songTitle(st)}, by ${st.song.artist}`) : null,
    st.images[0] ? tourFigure(st.images[0]) : null,
    paras(st.text),
    st.quote ? h("blockquote", {}, h("p", {}, st.quote.text), st.quote.by ? h("cite", {}, st.quote.by) : null) : null,
    st.images.slice(1).map((im) => tourFigure(im)),
    st.outro ? [h("h3", {}, "After the tour"), paras(st.outro)] : null,
    r.next ? h("p", { class: "tour-next" }, h("small", {}, "Next"), h("span", {}, r.next.title || songTitle(r.next), h("i", {}, ` · ${r.next.song.artist}`))) : null,
    st.outro ? tourSources({ sources: st.sources, licence: st.licence }) : null].flat(Infinity).filter((k) => k != null && k !== false));
}
function bookAgeLabel(book) {
  const age = book.minimum_age;
  if (book.age_band) return book.age_band === "18+" ? "18+" : `Ages ${book.age_band}`;
  return age == null ? "Unrated" : age === 0 ? "All ages" : `Ages ${age}+`;
}
async function seriesView(name) {
  const P = S.pid;
  const [all, { prog }] = await Promise.all([rpc(P, ["books", "series"]), bookPlaces(P)]);
  const se = (all.series_loop || []).find((x) => x.name === name);
  if (!se) return empty("No such series", "It may have been renamed, or none of its books can play on this player.");
  const cur = seriesChoice(se, prog);
  const authors = [...new Map(se.books.filter((b) => b.author).map((b) => [b.author, b.author_id])).entries()];
  const about = h("div", { class: "synopsis" });
  rpc(P, ["books", "seriesinfo", `name:${name}`]).then((x) => {
    if (x.text) about.replaceChildren(clampText(x.text, h("a", { href: x.url, target: "_blank", rel: "noopener" }, `Read more on ${x.source}`)));
  }).catch(() => {});
  const books = se.books.map((b) => ({
    ...b, position_ms: prog[b.album_id]?.position_ms,
    label: [prog[b.album_id]?.next_in_series ? "Up next" : null, b.part ? `Book ${b.part}` : null].filter(Boolean).join(" · "),
  }));
  return h("div", { class: "book-shelf" },
    h("div", { class: "series-head" },
      h("h1", {}, se.name),
      h("p", {}, authors.map(([a, id], i) => [i ? ", " : "", id ? h("a", { href: `#/books/${id}` }, a) : a]), `, ${se.count} ${se.count === 1 ? "book" : "books"}`),
      about,
      h("div", { class: "bar-row" }, h("button", { class: "btn", onclick: () => play([`album_id:${cur.album_id}`, "book:1"]) },
        prog[cur.album_id]?.position_ms ? `Continue ${cur.part ? `book ${cur.part}` : cur.title}` : `Start ${cur.part ? `book ${cur.part}` : cur.title}`))),
    grid(books, (b) => bookTile(b), ["", ""]));
}
function bookTile(b) {
  const id = b.album_id ?? b.id;
  const started = b.position_ms != null && b.position_ms > 0;
  const pct = b.duration_ms ? Math.min(100, (100 * (b.position_ms || 0)) / b.duration_ms) : 0;
  const title = b.title || b.album;
  return bookCollection(b, h("div", { class: "tile" },
    h("a", { class: "tile-link", href: `#/book/${id}` },
      h("span", { class: "art" }, h("img", { loading: "lazy", alt: "", src: cover(b.artwork_track_id), srcset: coverSrcset(b.artwork_track_id), sizes: TILE_SIZES }),
        started ? h("span", { class: "art-meter", title: `${fmtMs(b.position_ms)} of ${fmtMs(b.duration_ms)}` }, h("span", { style: `width:${pct}%` })) : null),
      h("b", {}, b.title || b.album), h("small", {}, [b.label, started ? `${fmtMs(Math.max(0, b.duration_ms - b.position_ms))} left` : b.label ? null : b.author || b.artist || ""].filter(Boolean).join(", "))),
    bookAction(id, title, started ? "Continue" : "Play")));
}
// A book's menu, wherever the book is shown. Books come from several lists,
// each with its own names for the same things.
function bookMenu(b) {
  const id = b.album_id ?? b.id, title = b.title || b.album, author = b.author || b.artist;
  const authorId = b.author_id ?? b.artist_id, started = b.position_ms > 0;
  return close => [
    menuHeading(title, author),
    menuChoice(started ? "Continue" : "Play", close, () => play([`album_id:${id}`, "book:1"])),
    started && menuChoice("Start over", close, () => play([`album_id:${id}`, "book:1", "restart:1"], "load", "Playing from the beginning")),
    started && menuChoice("Forget progress", close, act(() => forgetBook(id, title))),
    authorId && menuChoice(`Go to ${author || "Author"}`, close, () => { location.hash = `#/books/${authorId}`; }),
    favouriteOption("album", [`album_id:${id}`], title)(close),
    mobile?.downloadButton("album", id, title),
  ];
}
const bookCollection = (b, el) => withMenu(el, b.title || b.album, bookMenu(b));
async function forgetBook(id, title) {
  if (!await ask(`Forget your place in ${title}?`)) return;
  await rpc(S.pid, ["books", "forget", `album_id:${id}`]);
  toast(`Forgot your place in ${title}`);
  route();
}
function grid(items, tile, emptyMsg) {
  return items.length ? h("div", { class: "grid" }, items.map(tile)) : empty(...emptyMsg);
}
// Small row button: icon and label; phones show just the icon.
// ---------------------------------------------------------------- Announcements
// Type or say something, or choose a sound, and send it to players. The server
// decides who may (src/http/announce.rs) and mixes it over the music.
const ANNOUNCE = { players: null, here: false };
async function announceInit() {
  const btn = $("#announce-btn");
  const info = await webFetch("/api/announce", { cache: "no-store" }).then((r) => (r.ok ? r.json() : null)).catch(() => null);
  btn.hidden = !info?.allowed;
}
$("#announce-btn").addEventListener("click", () => act(openAnnounce)());

const toBase64 = (bytes) => {
  let s = "";
  for (let i = 0; i < bytes.length; i += 0x8000) s += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  return btoa(s);
};
/** Plays a sound file (base64) on this device only, one at a time. Gives its length in seconds. */
const listenHere = (() => {
  let context = null, source = null;
  const stop = () => { try { source?.stop(); } catch { /* ended */ } source = null; };
  const play = async (audio, ended) => {
    stop();
    context ||= new AudioContext();
    await context.resume();
    const bytes = Uint8Array.from(atob(audio), (c) => c.charCodeAt(0));
    const buffer = await context.decodeAudioData(bytes.buffer);
    const mine = source = context.createBufferSource();
    mine.buffer = buffer;
    mine.connect(context.destination);
    mine.onended = () => { if (source === mine) source = null; ended?.(); };
    mine.start();
    return buffer.duration;
  };
  return { play, stop };
})();

/** A recording as 24 kHz mono WAV: { audio: base64, secs }. */
async function recordingToWav(blob) {
  const context = new AudioContext();
  let sound;
  try { sound = await context.decodeAudioData(await blob.arrayBuffer()); }
  finally { context.close(); }
  const rate = 24_000, offline = new OfflineAudioContext(1, Math.max(1, Math.ceil(sound.duration * rate)), rate);
  const source = offline.createBufferSource();
  source.buffer = sound;
  source.connect(offline.destination);
  source.start();
  const samples = (await offline.startRendering()).getChannelData(0);
  const view = new DataView(new ArrayBuffer(44 + samples.length * 2));
  const text = (at, s) => [...s].forEach((c, i) => view.setUint8(at + i, c.charCodeAt(0)));
  text(0, "RIFF"); view.setUint32(4, 36 + samples.length * 2, true); text(8, "WAVEfmt ");
  view.setUint32(16, 16, true); view.setUint16(20, 1, true); view.setUint16(22, 1, true);
  view.setUint32(24, rate, true); view.setUint32(28, rate * 2, true); view.setUint16(32, 2, true); view.setUint16(34, 16, true);
  text(36, "data"); view.setUint32(40, samples.length * 2, true);
  samples.forEach((v, i) => view.setInt16(44 + i * 2, Math.max(-1, Math.min(1, v)) * 32767, true));
  return { audio: toBase64(new Uint8Array(view.buffer)), secs: sound.duration };
}

/** Hold to talk: records while held. Letting go hands over `send(blob)`;
    letting go over the bin, or any interruption, drops the recording.
    `ready()` is false if something's missing. `say` changes the line under
    the button, and `warn` is for what stops it working. */
const TALK_HINT = "Let go to send, or slide to the bin to drop it.";
function pushToTalk({ maxSecs, say, warn, ready, send }) {
  const label = h("b", {}, "Hold to talk");
  const btn = h("button", { type: "button", class: "talk-btn", "aria-label": "Hold to talk", "aria-describedby": "talk-status" }, svgIcon("talkie"), label);
  const bin = h("button", { type: "button", class: "talk-bin", "aria-label": "Discard recording", onclick: () => finish(false) }, svgIcon("bin"), h("span", {}, "Bin"));
  const grille = h("canvas", { "aria-hidden": "true" });
  const box = h("div", { class: "talk" }, grille, btn, bin);
  const HOLD = "Keep holding while you talk.";
  // The grille: rows of dots that light with the voice, outwards from the button.
  const heard = [];
  const paint = () => {
    const w = grille.clientWidth, hh = grille.clientHeight, ratio = Math.min(2, devicePixelRatio || 1);
    if (!w || !hh) return;
    if (grille.width !== Math.round(w * ratio) || grille.height !== Math.round(hh * ratio)) { grille.width = Math.round(w * ratio); grille.height = Math.round(hh * ratio); }
    const g = grille.getContext("2d"), css = getComputedStyle(box), pitch = 8;
    const on = css.getPropertyValue("--phosphor"), off = css.getPropertyValue("--glass-line");
    g.setTransform(ratio, 0, 0, ratio, 0, 0);
    g.clearRect(0, 0, w, hh);
    const across = Math.floor(w / 2 / pitch), up = Math.floor((hh / 2 - 8) / pitch), edge = btn.offsetWidth / 2 / pitch;
    for (let x = -across; x <= across; x++) for (let y = -up; y <= up; y++) {
      if (Math.hypot(x, y) < edge + 1.4) continue;
      const level = heard[Math.max(0, Math.round(Math.abs(x) - edge))] || 0;
      g.fillStyle = level > 0.02 && Math.abs(y) <= level * up ? on : off;
      g.beginPath();
      g.arc(w / 2 + x * pitch, hh / 2 + y * pitch, 1.6, 0, 7);
      g.fill();
    }
  };
  const resized = new ResizeObserver(paint);
  resized.observe(grille);
  const watch = (one) => {
    try {
      one.context = new AudioContext();
      one.meter = one.context.createAnalyser();
      one.meter.fftSize = 1024;
      one.context.createMediaStreamSource(one.stream).connect(one.meter);
    } catch { /* It records without a meter. */ }
    const wave = new Float32Array(1024);
    let last = 0;
    const tick = (at) => {
      if (now !== one) return;
      requestAnimationFrame(tick);
      if (!one.began || one.full || at - last < 40) return;
      last = at;
      let sum = 0;
      if (one.meter) { one.meter.getFloatTimeDomainData(wave); for (const v of wave) sum += v * v; }
      heard.unshift(Math.min(1, Math.sqrt(sum / wave.length) * 6));
      heard.length = Math.min(heard.length, 80);
      paint();
      const secs = (performance.now() - one.began) / 1000;
      box.style.setProperty("--used", `${Math.min(1, secs / maxSecs)}turn`);
      if (!over) label.textContent = fmt(secs);
    };
    requestAnimationFrame(tick);
  };
  // `now`: the recording under way. `by`: the pointer id, "key" or "press"
  // (a screen reader's activation, which can't hold).
  let now = null, by = null, over = false;
  const look = () => {
    const on = !!now?.began;
    box.dataset.state = !on ? "" : over ? "drop" : now.full ? "full" : "on";
    label.textContent = !on ? "Hold to talk" : over ? "Drop it" : now.full ? "Time's up" : fmt((performance.now() - now.began) / 1000);
    if (!on) { heard.length = 0; box.style.removeProperty("--used"); paint(); }
    btn.setAttribute("aria-label", on && by === "press" ? "Send recording" : "Hold to talk");
    // Nothing on the page should scroll or be selected under a held thumb.
    const dialog = box.closest("dialog");
    dialog?.classList.toggle("talking", by !== null && by !== "press");
    // A stray press outside doesn't cost a recording.
    if (dialog) { if (now) dialog.dataset.busy = "1"; else delete dialog.dataset.busy; }
  };
  async function start(how) {
    if (now) return;
    if (!ready()) return;
    listenHere.stop();
    by = how; over = false;
    const mine = now = { chunks: [], began: 0, full: false };
    say("Opening the microphone…");
    look();
    let stream;
    try { stream = await navigator.mediaDevices.getUserMedia({ audio: { echoCancellation: true, noiseSuppression: true, autoGainControl: true } }); }
    catch (e) {
      if (now !== mine) return;
      now = by = null; look();
      say(TALK_HINT);
      warn(e.name === "NotFoundError" ? "This device has no microphone." : "Trill needs permission to use the microphone. Allow it in this app's or site's settings.");
      return;
    }
    // Let go before it opened, most likely to answer the permission question.
    if (now !== mine) { stream.getTracks().forEach((t) => t.stop()); return; }
    mine.stream = stream;
    watch(mine);
    // A call, or another app, taking the microphone.
    stream.getTracks().forEach((t) => { t.onended = () => { if (now === mine && !mine.full) finish(false, "Discarded: something else took the microphone."); }; });
    const rec = mine.rec = new MediaRecorder(stream);
    rec.ondataavailable = (e) => { if (e.data.size) mine.chunks.push(e.data); };
    mine.stopped = new Promise((done) => { rec.onstop = done; });
    rec.onstart = () => {
      if (now !== mine) return;
      mine.began = performance.now();
      look();
      say(by === "press" ? "Recording. Press again to send, or press Discard recording." : by === "key" ? "Recording. Let go to send, or press Escape to drop it." : TALK_HINT);
      navigator.vibrate?.(30);
      mine.timer = setTimeout(() => {
        mine.full = true;
        halt(mine);
        look();
        say(`That's the longest a message can be. ${by === "press" ? "Press again" : "Let go"} to send it.`);
        navigator.vibrate?.([30, 60, 30]);
      }, (maxSecs - 0.5) * 1000);
    };
    rec.start();
  }
  const halt = (one) => {
    clearTimeout(one.timer);
    if (one.rec?.state === "recording") one.rec.stop();
    one.stream?.getTracks().forEach((t) => t.stop());
    one.context?.close().catch(() => {});
    one.context = null;
  };
  function finish(keep, why) {
    const one = now;
    if (!one) return;
    const heard = one.began ? performance.now() - one.began : 0;
    now = by = null; over = false;
    halt(one);
    look();
    if (!keep) { say(why || "Discarded."); return; }
    if (heard < 400) { say(HOLD); return; }
    one.stopped.then(() => send(new Blob(one.chunks, { type: one.rec.mimeType })));
  }
  const overBin = (e) => { const r = bin.getBoundingClientRect(), slack = 16; return e.clientX > r.left - slack && e.clientX < r.right + slack && e.clientY > r.top - slack && e.clientY < r.bottom + slack; };
  btn.addEventListener("pointerdown", (e) => {
    if (e.button || by !== null) return;
    e.preventDefault();
    btn.focus({ preventScroll: true });
    // Sliding off the button, or the dialog, doesn't let go of it.
    btn.setPointerCapture(e.pointerId);
    start(e.pointerId);
  });
  btn.addEventListener("pointermove", (e) => {
    if (by !== e.pointerId || !now?.began) return;
    const was = over;
    over = overBin(e);
    if (over !== was) { look(); if (over) navigator.vibrate?.(10); }
  });
  btn.addEventListener("pointerup", (e) => { if (by === e.pointerId) finish(!overBin(e) || !now?.began); });
  for (const lost of ["pointercancel", "lostpointercapture"]) {
    btn.addEventListener(lost, (e) => { if (by === e.pointerId) finish(false, now?.began ? "Discarded: that was interrupted." : HOLD); });
  }
  btn.addEventListener("contextmenu", (e) => e.preventDefault());
  btn.addEventListener("keydown", (e) => {
    if (e.key !== " " && e.key !== "Enter") return;
    e.preventDefault();
    if (!e.repeat && by === null) start("key");
    else if (!e.repeat && by === "press") finish(true);
  });
  btn.addEventListener("keyup", (e) => {
    if (e.key !== " " && e.key !== "Enter") return;
    e.preventDefault();
    if (by === "key") finish(true);
  });
  btn.addEventListener("blur", () => { if (by === "key") finish(false); });
  // A screen reader can only press: once to start, again to send.
  btn.addEventListener("click", (e) => { if (e.detail === 0) (by === "press" ? finish(true) : start("press")); });
  const away = () => { if (document.hidden) finish(false, "Discarded: Trill went into the background."); };
  document.addEventListener("visibilitychange", away);
  look();
  return { box, busy: () => !!now, drop: (why) => finish(false, why), close: () => { finish(false); resized.disconnect(); document.removeEventListener("visibilitychange", away); } };
}

async function openAnnounce() {
  const info = await api("GET", "/api/announce");
  if (!info.allowed) { $("#announce-btn").hidden = true; throw new Error(info.reason || "You can't make announcements"); }
  const players = info.players || [], sounds = info.sounds || [];

  // ---- Who hears it: a menu in the heading.
  const small = (p) => [p.on ? null : "Off: this wakes it", p.with?.length ? `With ${p.with.join(", ")}` : null,
    p.away ? "Away from home" : null, p.rule ? p.rule[0].toUpperCase() + p.rule.slice(1) : null].filter(Boolean).join(". ");
  const all = h("input", { type: "checkbox", name: "all" }), here = h("input", { type: "checkbox", name: "here" });
  const boxes = players.map((p) => h("input", { type: "checkbox", value: p.id }));
  const remembered = Array.isArray(ANNOUNCE.players) ? ANNOUNCE.players : [S.pid];
  all.checked = ANNOUNCE.players === "all";
  here.checked = ANNOUNCE.here;
  boxes.forEach((b) => { b.checked = !all.checked && remembered.includes(b.value); });
  const chosen = () => (all.checked ? "all" : boxes.filter((b) => b.checked).map((b) => b.value));
  const choice = (box, name, note) => h("label", {}, box, h("span", {}, name, note ? h("small", {}, note) : null), svgIcon("check"));
  const menu = h("div", { class: "announce-players", popover: "", role: "group", "aria-label": "Play on" },
    choice(all, "All that are on", "Except any away from home"),
    players.map((p, i) => choice(boxes[i], p.name, small(p))),
    choice(here, "This device", "To hear it yourself"));
  const names = h("span", {});
  const to = h("button", { type: "button", class: "announce-to", "aria-haspopup": "true", "aria-expanded": "false" }, svgIcon("speaker"), names, svgIcon("down"));
  const openMenu = () => {
    if (menu.matches(":popover-open")) return;
    menu.showPopover({ source: to });
    const r = to.getBoundingClientRect();
    menu.style.top = `${r.bottom + 6}px`;
    menu.style.left = `${Math.max(8, r.right - menu.offsetWidth)}px`;
    menu.style.maxHeight = `${innerHeight - r.bottom - 18}px`;
  };
  // A press outside closes the menu before the click arrives, so note how it was.
  let wasOpen = false;
  to.addEventListener("pointerdown", () => { wasOpen = menu.matches(":popover-open"); });
  to.addEventListener("click", () => { if (wasOpen) menu.hidePopover(); else openMenu(); wasOpen = false; });
  menu.addEventListener("toggle", (e) => to.setAttribute("aria-expanded", String(e.newState === "open")));
  menu.addEventListener("change", (e) => {
    // Everything that's on, or some by name.
    if (e.target === all && all.checked) boxes.forEach((b) => { b.checked = false; });
    else if (e.target !== here && e.target.checked) all.checked = false;
    ANNOUNCE.players = chosen();
    ANNOUNCE.here = here.checked;
    draw();
  });
  const someone = () => {
    if (here.checked || chosen().length) return true;
    toast("Choose a player first.", true);
    to.classList.add("wanted");
    return false;
  };

  // ---- Sending. What happened goes in a toast.
  const hint = h("p", { class: "talk-hint", id: "talk-status", role: "status" }, TALK_HINT);
  const say = (text) => { hint.textContent = text; };
  const kept = h("div", { class: "announce-kept" });
  // `what` is { text }, { audio } or { sound }. Resolves to true if it went.
  // `latest`: is it still the last one pressed? A sound only reports trouble.
  const deliver = async (what, ids, force, latest = () => true) => {
    const r = await api("POST", "/api/announce", { ...what, ...(ids === "all" ? {} : { players: ids }), force });
    if (r.error) throw new Error(r.error);
    if (!latest()) return true;
    const sent = r.sent || [], skipped = r.skipped || [], again = skipped.filter((s) => s.can_force);
    const went = sent.length ? `Sent to ${sent.length > 3 ? `${sent.length} players` : sent.join(", ")}.` : "";
    if (skipped.length) {
      const why = [went, ...skipped.map((s) => `${s.name} ${s.reason}.`)].filter(Boolean).join(" ");
      if (again.length) actToast(why, "Announce anyway", () => deliver(what, again.map((s) => s.id), true).catch((e) => failed(e, what, again.map((s) => s.id), true)));
      else toast(why, !sent.length, 6000);
    } else if (!sent.length) toast("No players are on. Choose one by name to wake it.", true, 6000);
    else if (!what.sound) toast(went);
    return sent.length > 0 || again.length > 0;
  };
  // What was said is kept until it's sent or thrown away.
  const failed = (e, what, ids, force) => {
    toast(`Not sent: ${e.message}`, true);
    if (!what.audio) return;
    const row = h("div", {}, h("span", {}, "Your recording wasn't sent."),
      h("button", { type: "button", class: "btn small", onclick: () => { row.remove(); deliver(what, ids, force).catch((again) => failed(again, what, ids, force)); } }, "Retry"),
      h("button", { type: "button", class: "btn small quiet", onclick: () => row.remove() }, "Discard"));
    kept.append(row);
  };

  // ---- Talk.
  const canTalk = window.isSecureContext && !!navigator.mediaDevices?.getUserMedia && typeof MediaRecorder !== "undefined";
  // One at a time, in the order they were said.
  let queue = Promise.resolve();
  const talk = canTalk ? pushToTalk({
    maxSecs: info.max_secs, say, warn: (text) => toast(text, true, 6000), ready: someone,
    send: (blob) => {
      const ids = chosen(), local = here.checked;
      say("Sending…");
      queue = queue.then(async () => {
        let what;
        try { what = { audio: (await recordingToWav(blob)).audio }; }
        catch { toast("That recording didn't work. Try again.", true); return; }
        if (local && dlg.isConnected) listenHere.play(what.audio).catch(() => {});
        if (ids.length) try { await deliver(what, ids, false); } catch (e) { failed(e, what, ids, false); }
      }).finally(() => { if (!talk.busy()) say(TALK_HINT); });
    },
  }) : null;

  // ---- Type: on a display like a Boom's, with the voice's progress under it.
  const text = h("textarea", { rows: 3, maxlength: info.max_text, placeholder: "Dinner's ready!", "aria-label": "Message", enterkeyhint: "send", spellcheck: "true" });
  const screen = h("div", { class: "announce-screen" }, text, h("i", { class: "announce-progress", "aria-hidden": "true" }));
  const count = h("small", { "aria-hidden": "true" });
  let busy = "", preview = { text: null, audio: null };
  const stopped = () => { screen.classList.remove("playing"); draw(); };
  const working = async (what, job) => {
    busy = what; draw();
    try { await job(); } catch (e) { toast(e.message, true); } finally { busy = ""; draw(); }
  };
  const speak = async (words) => {
    if (preview.text !== words) {
      const r = await api("POST", "/api/announce/preview", { text: words });
      if (r.error) throw new Error(r.error);
      preview = { text: words, audio: r.audio };
    }
    if (!dlg.isConnected) return;
    const secs = await listenHere.play(preview.audio, stopped);
    screen.classList.remove("playing");
    screen.style.setProperty("--secs", `${secs}s`);
    void screen.offsetWidth; // from the start again
    screen.classList.add("playing");
  };
  const hear = h("button", { type: "button", class: "btn", onclick: () => {
    if (screen.classList.contains("playing")) listenHere.stop();
    else working("hear", () => speak(text.value.trim()));
  } });
  const sendText = () => {
    const words = text.value.trim();
    if (!words || busy || !someone()) return;
    working("send", async () => {
      listenHere.stop();
      const ids = chosen();
      // Kept on the display if it fails, so Send is the retry.
      const went = !ids.length || await deliver({ text: words }, ids, false).catch((e) => { throw new Error(`Not sent: ${e.message}`); });
      if (here.checked) await speak(words);
      if (went && ids.length && text.value.trim() === words) text.value = "";
    });
  };
  const send = h("button", { type: "button", class: "btn", onclick: sendText });
  text.addEventListener("keydown", (e) => {
    if (e.key !== "Enter" || e.shiftKey || e.isComposing) return;
    e.preventDefault();
    sendText();
  });

  // ---- The soundboard: one press plays a sound on the chosen players.
  const fetched = new Map(); // sounds already here, to play on this device
  let presses = 0;
  const playSound = (s, pad) => {
    if (!someone()) return;
    listenHere.stop();
    const press = ++presses, latest = () => press === presses && dlg.isConnected;
    pad.classList.remove("lit");
    void pad.offsetWidth;
    pad.classList.add("lit");
    const ids = chosen();
    // At once: the last one pressed is the one to hear, so they don't queue.
    if (ids.length) deliver({ sound: s.id }, ids, false, latest).catch((e) => { if (latest()) toast(`Not sent: ${e.message}`, true); });
    if (here.checked) act(async () => {
      if (!fetched.has(s.id)) {
        const r = await api("POST", "/api/announce/preview", { sound: s.id });
        if (r.error) throw new Error(r.error);
        fetched.set(s.id, r.audio);
      }
      if (latest()) await listenHere.play(fetched.get(s.id));
    })();
  };
  const board = sounds.length || info.sounds_folder ? h("section", { class: "announce-sounds", "aria-label": "Soundboard" }, sounds.length
    ? [...new Set(sounds.map((s) => s.group))].map((group) => h("section", { "aria-label": group || "Sounds" },
      h("h3", {}, group || "Sounds"),
      h("div", { class: "sound-pads" }, sounds.filter((s) => s.group === group).map((s) => {
        const pad = h("button", { type: "button", onclick: () => playSound(s, pad) }, s.name);
        return pad;
      }))))
    : h("p", { class: "muted" }, "There are no sounds yet. Put audio files in ", h("code", {}, info.sounds_folder || "soundboard"), " on the server, in a folder for each group. Each button is named after its file.")) : null;

  const dlg = h("dialog", { class: `dlg announce-dlg${board ? "" : " no-board"}`, "aria-labelledby": "announce-title" },
    h("div", { class: "dlg-head" }, h("h2", { id: "announce-title" }, "Announce"), to),
    h("div", { class: "dlg-body" },
      h("div", { class: "announce-say" },
        talk ? h("div", { class: "talk-panel" }, talk.box, hint, kept)
          : h("p", { class: "muted" }, window.isSecureContext ? "This browser can't record, so messages are typed here."
            : "Browsers only allow the microphone over HTTPS. Open Trill at its https:// address, or use the Android app, to talk."),
        info.typed ? h("div", { class: "announce-write" }, screen, h("div", { class: "announce-acts" }, count, hear, send))
          : h("p", { class: "muted" }, "Typed messages need Piper. ", S.admin ? h("a", { href: "#/settings/announcements", onclick: () => dlg.close() }, "Set it up") : "An admin can set it up in Settings → Announcements.")),
      board),
    menu);
  function draw() {
    const words = !!text.value.trim(), picked = players.filter((p, i) => boxes[i].checked).map((p) => p.name);
    const list = [...(all.checked ? ["All that are on"] : picked), ...(here.checked ? ["This device"] : [])];
    names.textContent = !list.length ? "Choose players" : list.length > 2 ? `${list[0]} and ${list.length - 1} more` : list.join(" and ");
    to.title = list.join(", ");
    to.classList.toggle("empty", !list.length);
    if (list.length) to.classList.remove("wanted");
    const playing = screen.classList.contains("playing");
    fill(hear, svgIcon(playing ? "stop" : "play"), busy === "hear" ? "Wait…" : playing ? "Stop" : "Listen");
    hear.title = "Hear it on this device first";
    hear.disabled = !!busy || !words;
    fill(send, svgIcon("talkie"), busy === "send" ? "Sending…" : "Send");
    send.disabled = !!busy || !words;
    count.textContent = words ? `${text.value.length} / ${info.max_text}` : "";
  }
  text.addEventListener("input", draw);
  // Escape drops a recording before it closes anything.
  dlg.addEventListener("keydown", (e) => { if (e.key === "Escape" && talk?.busy()) { e.preventDefault(); e.stopPropagation(); talk.drop(); } });
  dlg.addEventListener("cancel", (e) => { if (e.target === dlg && talk?.busy()) { e.preventDefault(); talk.drop(); } });
  dlg.addEventListener("close", () => { talk?.close(); listenHere.stop(); dlg.remove(); });
  draw();
  showDialog(dlg);
  if (info.typed && !mobile && !phone()) text.focus();
}

// ------------------------------------------------------------------ Ask
// The assistant panel: conversations with the agent Trill runs (DJ sets,
// tours of discovery, library care). Admins only; the server says whether
// an agent is set up.
const ASK = { id: null, info: null, timer: 0, draft: "" };
async function askInit() {
  const btn = $("#ask-btn");
  if (!S.admin) { btn.hidden = true; askClose(); return; }
  try {
    ASK.info = await api("GET", "/api/assistant");
    btn.hidden = ASK.info.backend?.backend === "off";
  } catch { btn.hidden = true; }
}
$("#ask-btn").addEventListener("click", () => ($("#ask").hidden ? askOpen() : askClose()));
function askOpen(id) {
  const panel = $("#ask");
  panel.hidden = false;
  document.body.classList.add("asking");
  $("#ask-btn").setAttribute("aria-expanded", "true");
  if (id !== undefined) ASK.id = id;
  askRender();
}
function askClose() {
  $("#ask").hidden = true;
  document.body.classList.remove("asking");
  $("#ask-btn").setAttribute("aria-expanded", "false");
}
function askChanged(session) {
  if ($("#ask").hidden) return;
  clearTimeout(ASK.timer);
  ASK.timer = setTimeout(() => (String(session) === String(ASK.id) ? askRender(true) : askRender(false, true)), 120);
}
// Plain text with **bold**, *italics*, `code` and "- " lists.
function mdLite(text) {
  const inline = (s) => s.split(/(\*\*[^*]+\*\*|\*[^*\s][^*]*\*|`[^`]+`)/).filter(Boolean).map((part) =>
    part.startsWith("**") ? h("b", {}, part.slice(2, -2)) : part.startsWith("`") ? h("code", {}, part.slice(1, -1))
      : part.length > 2 && part.startsWith("*") ? h("i", {}, part.slice(1, -1)) : part);
  const out = [];
  let list = null;
  for (const line of String(text).split("\n")) {
    const item = line.match(/^\s*(?:[-*•]|\d+\.)\s+(.*)/);
    if (item) { if (!list) out.push(list = h("ul", {})); list.append(h("li", {}, inline(item[1]))); continue; }
    list = null;
    if (line.trim()) out.push(h("p", {}, inline(line.replace(/^#+\s*/, ""))));
  }
  return out;
}
const ASK_STARTERS = [
  ["DJ a mood", () => `Be my DJ on ${$("#chip-name").textContent || "this player"}. The mood: `],
  ["Take me on a tour", () => `Take me on a guided tour of discovery through my library on ${$("#chip-name").textContent || "this player"}. Start from `],
  ["Import a guide", () => "Import this list as a Listening Guide with its artwork and notes. "],
  ["Check the library", () => "Go through the library issues and tell me what needs attention."],
];
async function askRender(keepScroll, listOnly) {
  const panel = $("#ask");
  const [overview, convo] = await Promise.all([
    api("GET", "/api/assistant").catch(() => ({ sessions: [] })),
    ASK.id && !listOnly ? api("GET", `/api/assistant/${ASK.id}`).catch(() => null) : null,
  ]);
  ASK.info = overview;
  const old = panel.querySelector(".ask-log");
  const nearBottom = !old || old.scrollHeight - old.scrollTop - old.clientHeight < 80;
  if (listOnly && ASK.id) { fill(panel.querySelector(".ask-pick") || h("i"), askPicker(overview)); return; }
  const problem = overview.backend && !overview.backend.ready ? h("p", { class: "warn" }, overview.backend.problem) : null;
  const log = h("div", { class: "ask-log", "aria-live": "polite" });
  if (convo) {
    let tools = null;
    for (const m of convo.messages) {
      if (m.role === "tool") {
        if (!tools) { tools = h("details", { class: "ask-tools" }, h("summary", {}, ""), h("ul", {})); log.append(tools); }
        tools.querySelector("ul").append(h("li", {}, m.text));
        const n = tools.querySelector("ul").children.length;
        tools.querySelector("summary").textContent = n === 1 ? m.text : `${n} steps`;
        continue;
      }
      tools = null;
      const cls = { user: "me", assistant: "bot", note: "note", event: "event", error: "err" }[m.role] || "bot";
      log.append(h("div", { class: `ask-msg ${cls}` }, m.role === "assistant" ? mdLite(m.text) : m.role === "note" ? [svgIcon("radio"), h("span", {}, m.text)] : m.text));
    }
    if (convo.running) log.append(h("div", { class: "ask-msg working" }, h("span", {}, "Working"), h("i", {}, ".", h("i", {}, "."), h("i", {}, "."))));
  } else {
    log.append(h("div", { class: "ask-intro" },
      h("p", {}, "Ask Trill to play something, be your DJ for a mood, take you on a tour of your own library, or look after it: tags, genres, covers and library issues."),
      h("div", { class: "chips" }, ASK_STARTERS.map(([label, text]) => h("button", { class: "chip", type: "button", onclick: () => {
        const box = panel.querySelector("textarea");
        box.value = text(); box.focus(); box.setSelectionRange(box.value.length, box.value.length);
      } }, label)))));
  }
  const box = h("textarea", { rows: 2, placeholder: convo ? "Reply…" : "What would you like?", "aria-label": "Message" });
  box.value = ASK.draft;
  box.addEventListener("input", () => (ASK.draft = box.value));
  const send = act(async () => {
    const text = box.value.trim();
    if (!text) return;
    box.value = ASK.draft = "";
    // The page behind the panel, so "this album" means something.
    const page = { page: location.hash || "#/", page_title: document.querySelector(".view h1")?.textContent?.trim() || null };
    if (ASK.id) await api("POST", `/api/assistant/${ASK.id}`, { text, player: S.pid || null, ...page });
    else ASK.id = (await api("POST", "/api/assistant", { text, player: S.pid || null, ...page })).id;
    askRender();
  });
  box.addEventListener("keydown", (e) => { if (e.key === "Enter" && !e.shiftKey && !e.isComposing) { e.preventDefault(); send(); } });
  const banner = convo?.active ? h("div", { class: "ask-session" },
    h("span", {}, `${convo.kind === "tour" ? "Tour" : "DJ"} on ${convo.player_name}`),
    h("button", { class: "btn", type: "button", title: `Stop the ${convo.kind === "tour" ? "tour" : "DJ"} (the music keeps playing)`,
      onclick: act(async () => { await api("DELETE", `/api/assistant/${ASK.id}`); askRender(); }) }, svgIcon("stop"), "Stop")) : null;
  fill(panel,
    h("div", { class: "ask-head" },
      h("h2", {}, "Ask Trill"),
      h("span", { class: "ask-pick" }, askPicker(overview)),
      h("button", { class: "ico", type: "button", "aria-label": "Close", title: "Close", onclick: askClose }, svgIcon("close"))),
    problem, banner, log,
    h("form", { class: "ask-compose", onsubmit: (e) => { e.preventDefault(); send(); } }, box,
      h("button", { class: "btn", type: "submit" }, "Send")));
  if (!keepScroll || nearBottom) log.scrollTop = log.scrollHeight;
  else if (old) log.scrollTop = old.scrollTop;
  if (!keepScroll) box.focus();
}
function askPicker(overview) {
  const sessions = overview.sessions || [];
  const select = h("select", { class: "inp", "aria-label": "Conversation", onchange: (e) => { ASK.id = e.target.value ? Number(e.target.value) : null; askRender(); } },
    h("option", { value: "" }, "New conversation"),
    sessions.map((s) => h("option", { value: s.id, selected: s.id === ASK.id ? true : null },
      `${s.active ? (s.kind === "tour" ? "● Tour: " : "● DJ: ") : ""}${s.title}`)));
  return select;
}
// The assistant's latest note for what's playing (DJ and tour sessions).
async function loadDjNote() {
  const el = $("#dj-note");
  if (!el || !S.pid) return;
  const r = await api("GET", `/api/assistant/notes?player=${enc(S.pid)}`).catch(() => ({}));
  if (!$("#dj-note")) return;
  el.hidden = !r.note;
  fill(el, r.note ? [svgIcon("radio"), h("span", {}, r.note.text)] : null);
}

// ------------------------------------------------------------------ plugin actions
// Plugins add buttons to named places (see ACTION_PLACES on the server). A
// place's actions are fetched once a minute at most; each button opens the
// action's form, prefilled from the item, so the request can be adjusted
// before the plugin is asked.
const actionLists = new Map();
const placeActions = (place) => {
  const hit = actionLists.get(place);
  if (hit && hit.at > Date.now() - 60000) return hit.list;
  const list = api("GET", `/api/plugin-actions?place=${enc(place)}`).then((r) => r.actions || []).catch(() => []);
  actionLists.set(place, { at: Date.now(), list });
  return list;
};
const ACTION_ICON = { download: "download", add: "add", search: "search", send: "next", star: "favourite", play: "play" };
const fillIn = (template, ctx) => String(template ?? "").replace(/\{(\w+)\}/g, (_, k) => ctx[k] ?? "").replace(/\s+/g, " ").trim();
// A song a plugin plays on demand (`plugin:<id>:track:<key>`).
const isPluginTrack = (url) => /^plugin:[^:]+:track:/.test(url || "");
// Keep a plugin's song in the library: its album's tags, to check and change first.
async function keepTrack(cur) {
  toast("Looking up its album…");
  const r = await api("GET", `/api/plugin-tracks/details?source=${enc(cur.url)}`);
  if (!r.ok) { toast(r.error || "Couldn't look it up"); return; }
  const t = r.tags || {};
  const fields = [
    { id: "title", label: "Title", kind: "text", value: t.title || cur.title || "" },
    { id: "artist", label: "Artist", kind: "text", value: t.artist || cur.artist || "" },
    { id: "album", label: "Album", kind: "text", value: t.album || cur.album || "" },
    { id: "album_artist", label: "Album artist", kind: "text", value: t.album_artist || t.artist || "", description: "The folder it's filed under." },
    { id: "year", label: "Year", kind: "number", value: t.year || "" },
    { id: "track", label: "Track number", kind: "number", value: t.track || "", description: t.tracks ? `Of ${t.tracks} on the album.` : null },
  ];
  const dialog = h("dialog", { class: "dlg", "aria-label": "Keep in the library" },
    h("div", { class: "dlg-head" }, h("h2", {}, "Keep in the library"), h("small", { class: "muted" }, "Written into the file as its tags, with the cover")),
    h("form", { onsubmit: act(async (event) => {
      event.preventDefault();
      const button = event.target.querySelector("[type=submit]");
      button.disabled = true;
      try {
        const v = pluginFieldValues(event.target, fields);
        const body = { source: cur.url, title: v.title, artist: v.artist, album: v.album, album_artist: v.album_artist,
          year: v.year > 0 ? v.year : null, track: v.track > 0 ? v.track : null, art: t.art || cur.artwork_url || null };
        await inBackground(dialog, `Keeping ${v.title || "it"}…`, async () => {
          const k = await api("POST", "/api/plugin-tracks/keep", body);
          if (!k.ok) throw new Error(k.error || "Couldn't keep it");
          toast(k.message || "Kept");
        });
      } finally { button.disabled = false; }
    }) },
      h("div", { class: "dlg-body" }, fields.map(pluginField)),
      h("div", { class: "dlg-foot" },
        h("button", { class: "btn quiet", type: "button", onclick: () => dialog.close() }, "Cancel"),
        h("button", { class: "btn", type: "submit" }, "Keep"))));
  dialog.addEventListener("close", () => dialog.remove());
  showDialog(dialog);
}
function runPluginAction(a, ctx) {
  const fields = (a.form || []).map((f) => ({ ...f, value: typeof f.default === "string" ? fillIn(f.default, ctx) : f.default }));
  const send = async (values) => {
    // One that plays finds the song and plays it now on this player.
    if (a.plays && !S.pid) throw new Error("Choose a player first");
    if (a.plays) toast(`Finding ${ctx.title || "it"}…`);
    const r = await api("POST", `/api/plugins/${enc(a.plugin)}/actions/${enc(a.id)}`, { context: ctx, values, player: a.plays ? S.pid : undefined });
    if (!r.ok) throw new Error(r.error || `${a.plugin_name} couldn't do that`);
    if (r.choices?.length) return pluginChoices(a, r, (picked) => send({ ...values, ...picked }));
    toast(r.message || "Done");
  };
  if (!fields.length) return act(() => send({}))();
  const dialog = h("dialog", { class: "dlg", "aria-label": a.title || a.label },
    h("div", { class: "dlg-head" }, h("h2", {}, a.title || a.label), h("small", { class: "muted" }, a.plugin_name)),
    h("form", { onsubmit: act(async (event) => {
      event.preventDefault();
      const button = event.target.querySelector("[type=submit]");
      button.disabled = true;
      const values = pluginFieldValues(event.target, fields);
      try { await inBackground(dialog, `${a.label}…`, () => send(values)); } finally { button.disabled = false; }
    }) },
      h("div", { class: "dlg-body" }, fields.map(pluginField)),
      h("div", { class: "dlg-foot" },
        h("button", { class: "btn quiet", type: "button", onclick: () => dialog.close() }, "Cancel"),
        h("button", { class: "btn", type: "submit" }, a.submit || a.label))));
  dialog.addEventListener("close", () => dialog.remove());
  showDialog(dialog);
}
// A plugin answered with choices: pick one to run the action with it.
function pluginChoices(a, r, run) {
  const dialog = h("dialog", { class: "dlg", "aria-label": a.title || a.label },
    h("div", { class: "dlg-head" }, h("h2", {}, a.title || a.label), h("small", { class: "muted" }, a.plugin_name)),
    h("div", { class: "dlg-body" }, r.message ? h("p", { class: "muted" }, r.message) : null,
      h("ul", { class: "list plugin-choices" }, r.choices.map((c) => h("li", {},
        h("button", { class: "main-col", type: "button", onclick: act(async (e) => {
          // Stays open so several can be picked; each one picked is marked.
          const b = e.currentTarget;
          b.disabled = true;
          try { await run(c.values); b.closest("li").classList.add("picked"); b.querySelector("small")?.append(" · Started"); } catch (err) { b.disabled = false; throw err; }
        }) }, h("b", {}, c.label), c.detail ? h("small", {}, c.detail) : null))))),
    h("div", { class: "dlg-foot" }, h("button", { class: "btn quiet", type: "button", onclick: () => dialog.close() }, "Done")));
  dialog.addEventListener("close", () => dialog.remove());
  showDialog(dialog);
}
// A slot that fills with a place's plugin actions when they arrive.
// `mini`: small icon buttons for list rows.
function pluginActions(place, ctx, mini) {
  const slot = h("span", { class: mini ? "plugin-acts mini-acts" : "plugin-acts" });
  placeActions(place).then((list) => fill(slot, list.map((a) => {
    const icon = ACTION_ICON[a.icon] || (a.plays ? "play" : "add");
    return mini ? miniBtn(icon, a.label, () => runPluginAction(a, ctx), `${a.label} (${a.plugin_name})`)
      : h("button", { class: "btn quiet", type: "button", title: `${a.label} (${a.plugin_name})`, onclick: () => runPluginAction(a, ctx) }, svgIcon(icon), h("span", {}, a.label));
  })));
  return slot;
}

const miniBtn = (icon, label, onclick, title) => h("button", { class: "mini", title: title || label, "aria-label": title || label, onclick }, svgIcon(icon), h("span", {}, label));
const trackThumbnail = (id) => h("img", { class: "track-thumbnail", src: cover(id, 80), alt: "", loading: "lazy" });
function menuChoice(label, close, run) {
  return h("button", { type: "button", onclick: () => { close(); run(); } }, label);
}
// What a menu is about: its title, with the artist or author beneath.
const menuHeading = (title, by) => h("p", { class: "menu-heading" }, h("b", {}, title), by && by !== title ? h("span", {}, by) : null);
function queueActions(params, close) {
  const key = S.status?.queue_key || "";
  const after = key.startsWith("album:") ? "Play After Album" : key.startsWith("playlist:") ? "Play After Playlist" : "Play After Source";
  return [
    menuChoice("Play Next", close, () => play(params, "insert")),
    menuChoice("Add to Queue", close, () => play(params, "add")),
    S.status?.queue_can_after && menuChoice(after, close, () => play(params, "after")),
  ];
}

// The row and its overflow button share a menu. Keep native scrolling and
// link activation unless a deliberate hold or horizontal movement wins.
let revealedRow;
function revealRow(row) {
  if (revealedRow) {
    revealedRow.classList.remove("revealed");
    $(".track-actions", revealedRow).inert = true;
  }
  revealedRow = row;
  if (row) {
    row.classList.add("revealed");
    $(".track-actions", row).inert = false;
  }
}
document.addEventListener("pointerdown", e => {
  if (revealedRow && !revealedRow.contains(e.target)) revealRow(null);
}, true);
document.addEventListener("keydown", e => {
  if (revealedRow && (e.key === "Escape" || !revealedRow.contains(e.target))) revealRow(null);
});
// Where a right click asks for its menu on the press (Linux and macOS), the
// release would count as a click outside the popover and close it: open it
// once the button is up. Holds and the keyboard open it straight away.
function afterPress(event, open) {
  if (!event?.buttons || ["touch", "pen"].includes(event.pointerType)) return open();
  addEventListener("pointerup", () => setTimeout(open), { once: true, capture: true });
}
function itemGestures(el, anchor, menu, swipe = false) {
  let press, timer, suppress = false;
  const show = () => {
    revealRow(null);
    openMoreMenu(anchor, menu);
  };
  const cancel = () => { clearTimeout(timer); press = null; };
  el.addEventListener("contextmenu", e => {
    if (e.target.closest(".track-actions")) return;
    e.preventDefault();
    if (!suppress) afterPress(e, show);
    suppress = true;
    cancel();
  });
  el.addEventListener("keydown", e => {
    if (e.key === "ContextMenu" || (e.shiftKey && e.key === "F10")) {
      e.preventDefault();
      show();
    }
  });
  el.addEventListener("pointerdown", e => {
    cancel();
    suppress = false;
    if (!e.isPrimary || e.pointerType === "mouse" || e.button || e.target.closest(".track-actions,.row-options,.queue-drag,.x")) return;
    press = { x: e.clientX, y: e.clientY, id: e.pointerId, axis: null };
    timer = setTimeout(() => {
      if (el.isConnected) { suppress = true; show(); }
      cancel();
    }, 480);
  });
  el.addEventListener("pointermove", e => {
    if (!press || e.pointerId !== press.id) return;
    const dx = e.clientX - press.x, dy = Math.abs(e.clientY - press.y);
    if (Math.hypot(dx, dy) <= 9) return;
    clearTimeout(timer);
    suppress = true;
    if (!swipe || press.x < 24) return;
    if (!press.axis) press.axis = Math.abs(dx) > 1.7 * dy ? "x" : "y";
    if (press.axis === "x" && Math.abs(dx) > 48 && Math.abs(dx) > 1.7 * dy) revealRow(dx > 0 ? el : null);
  }, { passive: true });
  el.addEventListener("pointercancel", cancel);
  el.addEventListener("pointerup", cancel);
  // Cancel the compatibility mouse click (and its popover light-dismiss)
  // on release after a hold. Scrolling itself remains native.
  el.addEventListener("touchend", e => {
    if (suppress && e.cancelable) e.preventDefault();
  }, { passive: false });
  el.addEventListener("click", e => {
    if (e.target.closest(".track-actions")) return;
    const dismiss = el === revealedRow && !e.target.closest(".row-options");
    if (dismiss || (suppress && e.detail !== 0)) {
      e.preventDefault();
      e.stopImmediatePropagation();
      if (dismiss && !suppress) revealRow(null);
      suppress = false;
    }
  }, true);
  return el;
}

function collectionMenu(title, params, extras, by) {
  return close => [
    menuHeading(title, by),
    menuChoice("Play", close, () => play(params)),
    menuChoice("Shuffle", close, () => play([...params, "order:shuffle"])),
    queueActions(params, close), selectionFavourite(title, params, close), extras?.(close),
  ];
}
// Artists, genres, years and saved playlists, by what plays them.
const FAVOURITE_SELECTIONS = { artist_id: "artist", genre_id: "genre", year: "year", playlist_id: "playlist" };
function selectionFavourite(title, [first], close) {
  const [key, id] = first.split(":");
  const kind = FAVOURITE_SELECTIONS[key];
  return kind ? favouriteOption("item", [`url:trill:${kind}:${id}`], title)(close) : null;
}
// Anything in the queue or a saved playlist: a song in the library, or a
// plugin's song, an episode, a station or a stream by its address.
function itemFavourite(it) {
  if (!it.remote && Number(it.id) >= 0) return ["song", [`track_id:${it.id}`]];
  return it.url ? ["item", [`url:${it.url}`, `title:${it.title || it.url}`]] : null;
}
function collection(el, title, params, extras, by) {
  return withMenu(el, title, collectionMenu(title, params, extras, by));
}
function withMenu(el, title, menu) {
  el.classList.add("collection");
  const link = el.matches("a") ? el : $("a", el);
  if (link !== el) {
    el.addEventListener("click", e => { if (!e.target.closest("button,a") && !e.defaultPrevented) link.click(); });
    const more = rowOptions(title, "More", menu);
    more.classList.add("collection-more");
    el.append(more);
  }
  return itemGestures(el, link, menu);
}
function albumCollection(a, el) {
  if ($("img", el)) {
    el.dataset.album = a.id;
    markAlbum(el);
  }
  return collection(el, a.album, [`album_id:${a.id}`], albumExtras(a), a.artist);
}
function albumExtras(a) {
  return close => [
    a.artist_id && menuChoice(`Go to ${a.artist || "Artist"}`, close, () => { location.hash = `#/artist/${a.artist_id}`; }),
    favouriteOption("album", [`album_id:${a.id}`], a.album)(close),
    mobile?.downloadButton("album", a.id, a.album),
    !a.singletons && !mobile?.demo && menuChoice("Edit album details", close, () => editAlbum(a.id)),
  ];
}
const canChooseLyrics = () => S.admin && !mobile?.demo;
function trackRow(t, start, lead, opts = {}) {
  const params = opts.selection || [`track_id:${t.id}`];
  const favourite = !opts.chapters && itemFavourite(t);
  const choose = close => [
    menuHeading(t.title, opts.chapters ? null : t.artist),
    menuChoice(opts.chapters ? "Play Chapter" : "Play", close, start),
    !opts.chapters && queueActions(params, close),
    !opts.chapters && t.album_id && menuChoice("Go to Album", close, () => { location.hash = `#/album/${t.album_id}`; }),
    !opts.chapters && (t.artist_credits?.length ? t.artist_credits : t.artist_id ? [[t.artist_id, t.artist]] : [])
      .map(([id, name]) => menuChoice(`Go to ${name || "Artist"}`, close, () => { location.hash = `#/artist/${id}`; })),
    favourite && favouriteOption(...favourite, t.title)(close),
    !opts.chapters && !t.remote && mobile?.downloadButton("track", t.id, t.title),
    !opts.chapters && !t.remote && canChooseLyrics() && menuChoice("Choose lyrics…", close, () => lyricsDialog([t.title, t.artist].filter(Boolean).join(", "), [t])),
  ];
  const shortcut = (action, label, icon) => h("button", { type: "button", "aria-label": label, title: label,
    onclick: () => { revealRow(null); play(params, action); } }, svgIcon(icon));
  const actions = !opts.chapters && h("div", { class: "track-actions", inert: true },
    shortcut("insert", "Play Next", "next"), shortcut("add", "Add to Queue", "add"));
  const main = h("button", { type: "button", class: "track-play", onclick: start },
    lead, h("span", { class: "main-col" }, h("b", {}, t.explicit == 1 ? [explicitMark(), " "] : null, t.title),
      opts.meta && h("small", {}, [t.artist, t.album].filter(Boolean).join(" · "))),
    h("span", { class: "d" }, t.duration ? fmt(t.duration) : ""));
  const more = rowOptions(t.title, "Track options", choose);
  const row = h("li", { class: `music-track${opts.mark?.has(t.id) ? " mark" : ""}`, style: opts.style, "data-track": t.id },
    actions, h("div", { class: "track-face" }, main, more));
  return itemGestures(row, more, choose, !!actions);
}
function trackList(tracks, playFrom, opts = {}) {
  if (!tracks.length) return empty("No songs here", "Nothing here is playable on this player.");
  const numbered = opts.numbers !== false;
  const hideExplicit = !opts.chapters && S.prefs?.hide_explicit;
  return h("ol", { class: numbered ? "list" : "list with-track-art" }, tracks.map((t, i) => {
    if ((opts.only && !opts.only.has(t.id)) || (hideExplicit && t.explicit == 1)) return null;
    const lead = numbered || t.remote ? h("span", { class: "n" }, t.tracknum && t.tracknum !== "0" ? t.tracknum : i + 1) : trackThumbnail(t.id);
    return trackRow(t, () => playFrom(t, i), lead, { ...opts, chapters: opts.chapters || !!t.book_id, selection: opts.select?.(i) });
  }));
}

// ---------------------------------------------------------------- home
const RAIL_BATCH = 16;

function playingItem() {
  const st = S.status;
  if (waitingForPlayer || st?.mode !== "play" || st.player_connected === 0) return null;
  return st.audiobook || st.playlist_loop?.[0];
}

// Shelves move in columns. The same albums fit eight to a column in a
// desktop list, or one to a column in a row of covers on smaller screens.
function musicRail(title, initial, tile, fetchPage, listening = false) {
  const track = h("div", { class: "music-rail-track" });
  const viewport = h("div", { class: "music-rail-window" }, track);
  const arrow = (label, dir) => h("button", { type: "button", class: `rail-arrow ${dir < 0 ? "prev" : "next"}`,
    "aria-label": `${label} in ${title}`, onclick: () => move(dir * columns) }, svgIcon("chevron"));
  const back = arrow("Previous", -1), forward = arrow("Next", 1);
  const controls = h("div", { class: "rail-controls" }, back, forward);
  const rail = h("section", { class: listening ? "listening-section" : "featured-shelf" },
    h("div", { class: "shelf-head" }, h("h2", { title }, title), controls), viewport);
  let start = 0, columns = 1, rows = 1, step = 0, more = false, pending = false, revision = 0;
  let gesture = null, suppressClick = false;
  let wheelDistance = 0, lastWheelAt = -Infinity;
  let tiles = [], mixes = [], visible = [];
  const limit = () => Math.max(0, Math.ceil(visible.length / rows) - columns);
  const position = (drag = 0) => {
    const offset = Math.min(limit() * step, Math.max(0, start * step - drag));
    track.style.transform = `translateX(${-offset}px)`;
  };
  const render = () => {
    start = Math.min(start, limit());
    position();
    controls.hidden = !limit() && !more;
    back.disabled = start === 0;
    forward.disabled = start >= limit() && !more;
    visible.forEach((item, i) => { item.inert = i < start * rows || i >= (start + columns) * rows; });
  };
  const layout = () => {
    const width = viewport.clientWidth;
    if (!width) return;
    const style = getComputedStyle(track);
    const gap = parseFloat(style.columnGap);
    const first = start * rows;
    rows = Number(style.getPropertyValue("--shelf-rows")) || 1;
    const minWidth = listening ? (width < 500 ? 154 : 216) : (width < 500 ? 78 : 102);
    columns = rows > 1 ? 1 : Math.min(RAIL_BATCH, Math.max(1, Math.floor((width + gap) / (minWidth + gap))));
    if (listening && visible.length > columns && (!mixes.length || columns === 1)) rows = 2;
    start = Math.floor(first / rows);
    step = (width + gap) / columns;
    track.style.setProperty("--rail-columns", columns);
    track.style.setProperty("--rail-rows", Math.min(visible.length, rows));
    render();
  };
  // Keep the server's page order separate from the cards on screen. Neither
  // hiding the playing album nor inserting mixes changes the next offset.
  const syncItems = () => {
    let next = tiles;
    if (listening) {
      const album = playingItem()?.album_id;
      next = tiles.filter(item => album == null || item.dataset.albumId !== String(album));
      mixes.forEach((card, i) => next.splice(2 * i + 1, 0, card));
      rail.hidden = !next.length;
    }
    if (visible.some((item, i) => item !== next[i])) track.replaceChildren(...next);
    else if (next.length > visible.length) track.append(...next.slice(visible.length));
    visible = next;
    if (rail.isConnected) layout();
  };
  const reset = (page) => {
    revision++;
    start = 0;
    wheelDistance = 0;
    more = page.more;
    pending = false;
    forward.removeAttribute("aria-busy");
    tiles = page.items.map(tile);
    syncItems();
  };
  const setMixes = (cards) => {
    mixes = cards;
    start = 0;
    syncItems();
  };
  async function move(amount) {
    if (!amount || pending) return;
    const target = Math.max(0, start + amount);
    if (target > limit() && more) {
      const current = revision;
      pending = true;
      forward.setAttribute("aria-busy", "true");
      try {
        const page = await fetchPage(tiles.length);
        if (revision !== current || !rail.isConnected) return;
        tiles = tiles.concat(page.items.map(tile));
        more = page.more && page.items.length > 0;
        syncItems();
      } catch (e) {
        if (revision === current && rail.isConnected) toast(e.message, true);
        return;
      } finally {
        if (revision === current) {
          pending = false;
          forward.removeAttribute("aria-busy");
        }
      }
    }
    start = target;
    render();
  }
  const ro = new ResizeObserver(() => {
    if (!viewport.isConnected) { ro.disconnect(); return; }
    layout();
  });
  ro.observe(viewport);
  rail.addEventListener("wheel", (e) => {
    if (e.ctrlKey || gesture?.dragging || !step) return;
    const sideways = Math.abs(e.deltaX) > Math.abs(e.deltaY) * 1.2;
    const delta = sideways ? e.deltaX : e.shiftKey ? e.deltaY : 0;
    if (!delta || (delta < 0 ? start === 0 : start >= limit() && !more)) {
      wheelDistance = 0;
      return;
    }
    if (e.cancelable) e.preventDefault();
    if (pending) return;
    if (e.timeStamp - lastWheelAt > 160 || Math.sign(delta) !== Math.sign(wheelDistance)) wheelDistance = 0;
    lastWheelAt = e.timeStamp;
    wheelDistance += delta * (e.deltaMode === 1 ? 16 : e.deltaMode === 2 ? viewport.clientWidth : 1);
    const threshold = Math.max(40, step * .35);
    const count = Math.min(columns, Math.floor(Math.abs(wheelDistance) / threshold));
    if (count) {
      wheelDistance = Math.sign(delta) * (Math.abs(wheelDistance) % threshold);
      move(Math.sign(delta) * count);
    }
  }, { passive: false });

  viewport.addEventListener("dragstart", (e) => e.preventDefault());
  viewport.addEventListener("pointerdown", (e) => {
    if (!e.isPrimary || e.button !== 0) return;
    suppressClick = false;
    gesture = { id: e.pointerId, x: e.clientX, y: e.clientY, dragging: false };
  });
  viewport.addEventListener("pointermove", (e) => {
    if (gesture?.id !== e.pointerId) return;
    const dx = e.clientX - gesture.x;
    if (!gesture.dragging) {
      const dy = Math.abs(e.clientY - gesture.y);
      if (dy > 8 && dy > Math.abs(dx)) { gesture = null; return; }
      if (Math.abs(dx) < 8) return;
      gesture.dragging = true;
      suppressClick = true;
      viewport.setPointerCapture(e.pointerId);
      track.classList.add("dragging");
    }
    position(dx);
  });
  const finish = (e) => {
    if (gesture?.id !== e.pointerId) return;
    const { x, dragging } = gesture;
    gesture = null;
    if (!dragging) return;
    track.classList.remove("dragging");
    position();
    const dx = x - e.clientX;
    if (e.type === "pointerup" && Math.abs(dx) >= 32) move(Math.sign(dx) * Math.max(1, Math.round(Math.abs(dx) / step)));
  };
  viewport.addEventListener("pointerup", finish);
  viewport.addEventListener("pointercancel", finish);
  viewport.addEventListener("pointerleave", () => { if (!gesture?.dragging) gesture = null; });
  viewport.addEventListener("click", (e) => {
    if (suppressClick && e.detail) {
      e.preventDefault();
      e.stopPropagation();
      suppressClick = false;
    }
  }, true);
  reset(initial);
  return { rail, controls, reset, syncItems, setMixes, get tiles() { return tiles; } };
}

function paintListening(tile, { position_ms, duration_ms, next_in_series }) {
  const pct = duration_ms ? Math.min(100, 100 * position_ms / duration_ms) : 0;
  const remaining = duration_ms ? `${fmtMs(duration_ms - position_ms)} left` : fmtMs(position_ms);
  $("small", tile).textContent = next_in_series ? `Next in ${next_in_series}` : remaining;
  const meter = $(".listening-meter", tile);
  if (duration_ms) meter.setAttribute("aria-valuenow", Math.floor(pct));
  meter.setAttribute("aria-valuetext", remaining);
  meter.firstChild.hidden = !position_ms;
  meter.firstChild.style.width = `${pct}%`;
}
function listeningTile(item) {
  const { kind, album_id, title, artist, artwork_track_id, next_in_series } = item;
  const book = kind === "book";
  const resume = () => play([`album_id:${album_id}`, ...(book ? ["book:1"] : ["resume:1"])]);
  const tile = h("div", { class: "listening-tile", "data-album-id": album_id },
    h("button", { class: "listening-play", type: "button", "aria-label": next_in_series ? `Start ${title}, next in ${next_in_series}` : `Continue ${title}`, onclick: resume },
      h("img", { loading: "lazy", alt: "", src: cover(artwork_track_id, 150) }), svgIcon("play")),
    h("a", { class: "listening-info", href: `#/${kind}/${album_id}`, title: [title, artist, next_in_series].filter(Boolean).join(" · ") },
      h("b", {}, title), h("span", {}, artist),
      h("small"), h("span", { class: "listening-meter", role: "progressbar", "aria-label": title }, h("span"))));
  paintListening(tile, item);
  return itemGestures(tile, $("a", tile), book ? bookMenu(item)
    : collectionMenu(title, [`album_id:${album_id}`], albumExtras({ id: album_id, album: title }), artist));
}
setInterval(() => {
  if (!document.hidden && S.status?.mode === "play" && !mobile?.local) S.refreshListening?.();
}, 15_000);

function asPage(data, key, start = 0) {
  const items = data[key] || [];
  return { items, more: data.has_more ?? (start + items.length < data.count) };
}
function listeningPage(player, library, start = 0) {
  return rpc(player, ["listening", start, RAIL_BATCH, `library_id:${library}`]);
}
function listeningSection(P, library, listening, suggestions) {
  const inProgress = (start) => listeningPage(P, library, start);
  const title = suggestions?.mixes?.length ? "Listen now" : "Continue listening";
  const progress = musicRail(title, asPage(listening, "items"), listeningTile,
    async (start) => asPage(await inProgress(start), "items", start), true);
  const section = progress.rail;
  if (suggestions?.mixes?.length) addMixes(P, suggestions, progress);
  let revision = 0, previous = listening;
  S.refreshListening = async () => {
    if (!section.isConnected || S.pid !== P) { S.refreshListening = null; return; }
    progress.syncItems();
    const request = ++revision;
    const data = await inProgress().catch(() => null);
    if (!data?.items || !section.isConnected || request !== revision) return;
    // Keep the scroll position and keyboard focus as the meters advance.
    if (data.count === previous.count && data.items.every((item, i) => item.album_id === previous.items[i]?.album_id && item.next_in_series === previous.items[i].next_in_series)) {
      data.items.forEach((item, i) => {
        if (item.position_ms !== previous.items[i].position_ms) paintListening(progress.tiles[i], item);
      });
    } else {
      progress.reset(asPage(data, "items"));
    }
    previous = data;
  };
  return section;
}

// Keep this strip and the full-screen grid on the same shuffle. Back from
// an album also restores the neighbouring covers without saving any artwork.
const pickSeed = () => Math.floor(Math.random() * 2 ** 32);
function randomAlbums(player, seed, filters = history.state?.albumFilters || []) {
  return rpc(player, ["albums", 0, 72, "tags:lja", "sort:random", `shuffle_seed:${seed}`, ...filters]);
}

// Keep filters with this visit, including Back from a record. Ordinary
// browsing needs no category requests until someone opens the controls.
function albumFilters(player, update) {
  let active = history.state?.albumFilters || [];
  const panel = h("form", { class: "album-filters", hidden: true, "aria-label": "Filter albums" });
  const toggle = h("button", { type: "button", class: "shelf-action filter-toggle", title: "Filter albums",
    "aria-label": "Filter albums", "aria-expanded": "false", onclick: () => show(panel.hidden) }, svgIcon("filter"));
  const submit = h("button", { class: "btn small", type: "submit" }, "Apply");
  const clear = h("button", { class: "shelf-action", type: "button", onclick: act(() => apply([])) }, "Clear");
  const select = (label) => h("select", { class: "inp", "aria-label": label }, h("option", { value: "" }, label));
  const heard = select("Any listening history"), genre = select("All genres"), decade = select("All decades");
  const fields = [heard, genre, decade];
  const option = (value, label) => h("option", { value, selected: active.includes(value) }, label);
  heard.append(option("album_history:played", "Played before"), option("album_history:rediscover", "Last played over 6 weeks ago"),
    option("album_history:unplayed", "Never played"));
  panel.append(...fields, submit, clear);
  panel.addEventListener("submit", act(async (event) => {
    event.preventDefault();
    await apply(fields.map((field) => field.value).filter(Boolean));
  }));
  async function apply(next) {
    if (submit.disabled) return;
    submit.disabled = clear.disabled = true;
    try {
      if (update) await update(next);
      if (!panel.isConnected || S.pid !== player) return;
      active = next;
      history.replaceState({ ...history.state, albumFilters: active }, "");
      if (!active.length) fields.forEach((field) => { field.value = ""; });
      if (update) show(!!active.length);
      else await route();
    } finally { submit.disabled = clear.disabled = false; }
  }
  let requested = false;
  function show(open) {
    panel.hidden = !open;
    toggle.setAttribute("aria-expanded", String(open));
    toggle.classList.toggle("active", !!active.length);
    if (!open || requested) return;
    requested = true;
    genre.disabled = decade.disabled = submit.disabled = true;
    Promise.all([cataloguePages(player, "genres", "previews:1"), cataloguePages(player, "years")]).then(([genres, years]) => {
      genre.append(...genres.map((g) => option(`genre_id:${g.id}`, g.genre)));
      const decades = new Set(years.map(({ year }) => Math.floor(year / 10) * 10));
      decade.append(...[...decades].map((d) => option(`decade:${d}`, d ? `${d}s` : "Other years")));
    }).catch((error) => { requested = false; if (panel.isConnected) toast(error.message, true); })
      .finally(() => { genre.disabled = decade.disabled = submit.disabled = false; });
  }
  show(!!active.length);
  return { toggle, panel };
}

function randomPicks(player, data, seed) {
  const strip = h("div", { class: "pick-strip" });
  const caption = h("span", { class: "pick-caption" });
  function pick(a) {
    const label = [a.album, a.artist].filter(Boolean).join(" · ");
    const show = () => { caption.textContent = label; };
    const clear = () => { caption.textContent = ""; };
    return albumCollection(a, h("div", { class: "album-pick", onmouseenter: show, onmouseleave: clear, onfocusin: show, onfocusout: clear },
      h("a", { href: `#/album/${a.id}`, title: label },
        h("img", { src: cover(a.artwork_track_id, 150), alt: label, loading: "lazy" }))));
  }
  let columns = 0;
  function display() {
    const width = strip.clientWidth;
    if (!width) return;
    const next = Math.min(36, Math.max(1, Math.floor(width / (width < 600 ? 50 : 64))));
    if (columns === next) return;
    columns = next;
    strip.style.setProperty("--picks", columns);
    const visible = data.albums_loop.slice(0, columns * 2);
    while (strip.childElementCount > visible.length) strip.lastChild.remove();
    strip.append(...visible.slice(strip.childElementCount).map(pick));
  }
  const ro = new ResizeObserver(() => {
    if (strip.isConnected) display();
    else ro.disconnect();
  });
  ro.observe(strip);
  const shuffle = h("button", { type: "button", class: "shelf-action", "aria-label": "Shuffle random picks", title: "Shuffle random picks",
    onclick: act(() => refresh(history.state?.albumFilters || [])) }, svgIcon("dice"));
  const one = h("button", { type: "button", class: "shelf-action play-pick", "aria-label": "Play one random album", title: "Play a random album from these picks",
    onclick: () => {
      const album = data.albums_loop[Math.floor(Math.random() * strip.childElementCount)];
      if (album) play([`album_id:${album.id}`], "load", `Playing ${album.album}`);
    } }, svgIcon("play"), h("span", {}, "Play one"));
  const full = h("button", { type: "button", class: "shelf-action random-grid-launch", "aria-haspopup": "dialog",
    title: "Open full grid", "aria-label": "Open full grid",
    onclick: () => openRandomGrid({ player, initial: data.albums_loop, seed, count: data.count, filters: history.state?.albumFilters }) },
    svgIcon("grid"), h("span", {}, "Open full grid"));
  const noMatch = h("p", { class: "muted", role: "status" }, "No albums match these filters.");
  function availability() {
    noMatch.hidden = !!data.albums_loop.length;
    full.disabled = one.disabled = shuffle.disabled = !noMatch.hidden;
  }
  async function refresh(filters) {
    const next = pickSeed();
    shuffle.disabled = one.disabled = full.disabled = toggle.disabled = panel.inert = true;
    try {
      const result = await randomAlbums(player, next, filters);
      if (!strip.isConnected || player !== S.pid) return;
      data = result;
      seed = next;
      history.replaceState({ ...history.state, pickSeed: seed }, "");
      columns = 0;
      strip.replaceChildren();
      display();
    } finally {
      toggle.disabled = panel.inert = false;
      availability();
    }
  }
  const { toggle, panel } = albumFilters(player, refresh);
  availability();
  return h("section", {},
    h("div", { class: "shelf-head" }, h("h2", {}, "Random picks"), shuffle, toggle, caption, one, full),
    panel, strip, noMatch);
}

// Keep the exact ordered selection in the link: a new recommendation
// made tomorrow must not change the list under a listener's finger.
async function mixView(title, ids) {
  if (!ids || !/^\d+(,\d+){0,99}$/.test(ids)) return empty("This mix is unavailable");
  const { titles_loop: tracks = [] } = await rpc(S.pid, ["titles", 0, 100, `track_id:${ids}`, "tags:adltSE"]);
  if (!tracks.length) return empty("This mix is unavailable");
  const params = [`track_id:${tracks.map(t => t.id).join(",")}`, `source:${title}`];
  return h("div", {}, h("div", { class: "head" }, h("h1", {}, title),
    h("div", { class: "bar-row" }, playGroup(params), moreButton(title, close => queueActions(params, close)))),
    trackList(tracks, (t, i) => play([...params, `play_index:${i}`]), { meta: true, numbers: false }));
}
function addMixes(player, initial, progress) {
  let blend;
  const auto = h("button", { type: "button", class: "play-for-me", title: "Blend these mixes into one queue", "aria-label": "Play for me",
    onclick: () => play([`track_id:${blend.join(",")}`, "source:Play for me"], "load", "Playing a blend of these mixes") },
    svgIcon("play"), h("span", {}, "Play for me"));
  function render({ mixes, play_for_me }) {
    blend = play_for_me;
    auto.hidden = mixes.length < 2 || !blend?.length;
    progress.setMixes(mixes.map(({ title, subtitle, covers, track_ids }) => {
      const count = catalogueCount(track_ids.length, "track");
      const detail = `Mix · ${count}`;
      const label = [title, detail, subtitle].filter(Boolean).join(" · ");
      const ids = track_ids.join(",");
      return collection(h("a", { href: `#/mix/${enc(title)}/${ids}`, class: "listening-tile mix", title: label },
        h("span", { class: "listening-play mix-art" }, (covers.length === 4 ? covers : [covers[0]]).map((id) =>
          h("img", { src: cover(id, 80), alt: "", loading: "lazy" }))),
        h("span", { class: "listening-info" }, h("b", {}, title), h("span", {}, subtitle), h("small", {}, detail))),
        title, [`track_id:${ids}`, `source:${title}`]);
    }));
  }
  render(initial);
  const shuffle = h("button", { type: "button", class: "shelf-action", title: "Shuffle mixes", "aria-label": "Shuffle mixes",
    onclick: act(async () => {
      shuffle.disabled = true;
      try {
        const seed = pickSeed();
        const data = await rpc(player, ["mixes", `shuffle_seed:${seed}`]);
        if (!progress.rail.isConnected || S.pid !== player || !data.mixes?.length) return;
        history.replaceState({ ...history.state, mixSeed: seed }, "");
        render(data);
      } finally { shuffle.disabled = false; }
    }) }, svgIcon("dice"));
  progress.controls.before(shuffle, auto);
}

function featuredAlbum(a, fresh) {
  const label = [a.album, a.artist].filter(Boolean).join(" · ");
  return albumCollection(a, h("div", { class: "tile featured-album" },
    h("a", { class: "tile-link", href: `#/album/${a.id}`, title: label },
      h("img", { loading: "lazy", alt: "", src: cover(a.artwork_track_id, 150) }),
      h("b", {}, a.album)),
    h("small", {}, a.explicit ? [albumExplicitMark(a), " "] : null,
      a.artist),
    h("span", { class: "album-date" }, fresh ? addedDate(a.addedTime) : a.year || "")));
}

async function featuredBody() {
  const P = S.pid;
  const seed = history.state?.pickSeed ?? pickSeed();
  if (history.state?.pickSeed == null) history.replaceState({ ...history.state, pickSeed: seed }, "");
  const albums = (sort, start = 0, tags = []) => rpc(P, ["albums", start, RAIL_BATCH, "tags:lyjaSEkD", `sort:${sort}`, ...tags]);
  const similarTags = [catalogueShuffle()];
  const [listening, fresh, similar, random, recent, suggestions] = await Promise.all([
    listeningPage(P, "music").catch(() => ({})),
    albums("new"),
    albums("similar", 0, similarTags).catch(() => ({})),
    randomAlbums(P, seed).catch(() => ({})),
    albums("recentlyplayed").catch(() => ({})),
    rpc(P, ["mixes", history.state?.mixSeed == null ? catalogueShuffle() : `shuffle_seed:${history.state.mixSeed}`]).catch(() => ({})),
  ]);
  const shelf = (title, initial, sort, tags) => initial.albums_loop?.length ? musicRail(title,
    asPage(initial, "albums_loop"), (a) => featuredAlbum(a, sort === "new"),
    async (start) => asPage(await albums(sort, start, tags), "albums_loop", start)).rail : null;
  if (similar.recent_albums?.length) similarTags.push(`recent_albums:${similar.recent_albums.join(",")}`);
  const similarTitle = similar.seed ? `Because you played ${similar.seed}` : "Like your recent listening";
  return h("div", { class: "music-featured" },
    listeningSection(P, "music", listening, suggestions),
    random.albums_loop && fresh.albums_loop?.length ? randomPicks(P, random, seed) : null,
    fresh.albums_loop?.length ? h("div", { class: "featured-shelves" },
      shelf("Recently added", fresh, "new"),
      shelf("Recently played", recent, "recentlyplayed"),
      shelf(similarTitle, similar, "similar", similarTags))
      : empty("Your library is empty", "Add music to your music folder and it will be picked up automatically."));
}

// ---------------------------------------------------------------- music
// Keep shuffled pages on one seed when paging or returning to this entry.
const catalogueShuffle = () => `shuffle_seed:${parseInt(entryKey().slice(0, 8), 36) >>> 0}`;

// Read the entire index in bounded pages.
async function cataloguePages(player, kind, ...tags) {
  const rows = [];
  for (;;) {
    const page = await rpc(player, [kind, rows.length, 5000, ...tags]);
    const batch = kind === "listening" ? page.items : page[`${kind}_loop`];
    rows.push(...batch);
    if (!batch.length || !page.count || rows.length >= page.count) return rows;
  }
}

function catalogueGroups(items, key) {
  const groups = new Map();
  for (const item of items) {
    const id = key(item);
    if (!groups.has(id)) groups.set(id, []);
    groups.get(id).push(item);
  }
  return groups;
}

const catalogueCount = (n, noun) => `${n.toLocaleString()} ${noun}${n === 1 ? "" : "s"}`;

// The server's textkeys already fold accents and skip leading articles.
// Keep all sections on one page so Back restores the same scroll position.
function catalogueIndex(items, key, layout, render) {
  const results = (rows) => h("div", { class: `catalogue-${layout}` }, rows.map(render));
  if (!key) return results(items);
  const letters = catalogueGroups(items, (item) => {
    const letter = key(item);
    return /^[A-Z]$/.test(letter) ? letter : "#";
  });
  if (letters.size < 2) return results(items);
  const targets = new Map();
  const sections = [];
  for (const [letter, rows] of letters) {
    const title = h("h2", { tabindex: "-1" }, letter);
    sections.push(h("section", {}, title, results(rows)));
    targets.set(letter, title);
  }
  return catalogueJumps(targets, sections);
}

function catalogueJumps(targets, content) {
  const nav = h("nav", { class: "catalogue-az", "aria-label": "Jump to letter" });
  for (const [letter, target] of targets) {
    nav.append(h("button", { type: "button", "aria-label": `Jump to ${letter}`, onclick: () => {
      target.scrollIntoView({ block: "start" });
      target.focus({ preventScroll: true });
    } }, letter));
  }
  return h("div", { class: "catalogue-index" }, nav, h("div", { class: "catalogue-sections" }, content));
}

function catalogueChoices(label, selected, options, change) {
  return h("div", { class: "catalogue-choices", role: "group", "aria-label": label },
    options.map(([value, text, icon]) => h("button", { type: "button", title: text, "aria-label": text, "aria-pressed": String(value === selected),
      onclick: (e) => {
        const button = e.currentTarget;
        if (button.getAttribute("aria-pressed") === "true") return;
        for (const b of button.parentNode.children) b.setAttribute("aria-pressed", String(b === button));
        change(value);
      },
    }, icon ? svgIcon(icon) : value.toUpperCase())));
}

function albumListRow(a) {
  const title = [a.album, a.artist].filter(Boolean).join(" · ");
  return albumCollection(a, h("div", { class: "catalogue-row" },
    h("a", { href: `#/album/${a.id}`, title },
      h("img", { loading: "lazy", src: cover(a.artwork_track_id, 150), alt: "" }),
      h("b", {}, a.explicit ? [albumExplicitMark(a), " "] : null, a.album)),
    h("span", {}, a.artist,
      a.year ? h("span", { class: "catalogue-mobile-year" }, `${a.artist ? " · " : ""}${a.year}`) : null),
    h("span", { title: "Year" }, a.year || "—"), h("span", { title: "Tracks" }, a.tracks),
    h("span", { title: "Length" }, a.duration ? fmt(a.duration) : "—"),
    h("span", { title: "Added" }, addedDate(a.addedTime))));
}

function shelfAlbum(a) {
  return albumCollection(a, h("div", {},
    h("a", { href: `#/album/${a.id}`, title: a.album },
      h("img", { loading: "lazy", src: cover(a.artwork_track_id, 150), alt: "" }),
      h("b", {}, a.album),
      h("small", {}, a.explicit ? [albumExplicitMark(a), " "] : null, a.year || ""))));
}

function albumArtistShelf(albums) {
  const { artist_id, artist } = albums[0];
  return h("div", { class: "catalogue-shelf" },
    h("div", { class: "catalogue-credit" },
      artist_id ? collection(h("a", { href: `#/artist/${artist_id}` }, artist), artist, [`artist_id:${artist_id}`, `source:${artist}`]) : artist || "Unknown artist",
      h("small", {}, catalogueCount(albums.length, "album"))),
    h("div", { class: "catalogue-covers" }, albums.map(shelfAlbum)));
}

// Off screen, the browser skips covers a block at a time: watching each cover
// by itself made every scrolled frame cost a phone several milliseconds. A
// letter's covers are one block, and an unlettered list is cut into blocks of
// whole rows. The browser needs a skipped block's height, so the scrollbar and
// Back stay right: it's worked out from a few tiles, as only one with no artist
// is any shorter.
function coverBlocks(body) {
  let blocks = [...body.querySelectorAll(".catalogue-grid")], settled = "";
  if (!blocks.length) return;
  const tiles = blocks.length === 1 ? [...blocks[0].children] : null;
  body.settle = () => {
    const tile = blocks[0].firstElementChild;
    if (!tile.offsetWidth) return;
    const { rowGap, columnGap } = getComputedStyle(blocks[0]), gap = parseFloat(rowGap);
    const { width } = tile.getBoundingClientRect();
    const height = Math.max(...[...blocks[0].children].slice(0, 12).map((t) => t.getBoundingClientRect().height));
    const columns = Math.max(1, Math.round((blocks[0].getBoundingClientRect().width + parseFloat(columnGap)) / (width + parseFloat(columnGap))));
    const now = `${columns} ${height} ${gap}`;
    if (now === settled) return;
    const recut = !settled.startsWith(`${columns} `);
    settled = now;
    if (tiles && recut) {
      const size = columns * Math.ceil(60 / columns), focused = tiles.find((t) => t.contains(document.activeElement)) && document.activeElement;
      const cut = [];
      for (let i = 0; i < tiles.length; i += size) cut.push(h("div", { class: "catalogue-grid" }, tiles.slice(i, i + size)));
      blocks[0].before(...cut);
      for (const old of blocks) old.remove();
      blocks = cut;
      focused?.focus({ preventScroll: true });
    }
    for (const block of blocks) {
      const rows = Math.ceil(block.childElementCount / columns);
      block.style.containIntrinsicBlockSize = `${rows * height + (rows - 1) * gap}px`;
    }
  };
  new ResizeObserver(body.settle).observe(body);
}

async function albumCatalogue(player, sort, newest) {
  const saved = store.get("albumLayout");
  const layout = saved === "shelves" && !newest ? "shelves" : saved === "list" ? "list" : "grid";
  const shelves = layout === "shelves";
  const byArtist = shelves || sort === "artistalbum";
  const order = byArtist ? "artistalbum" : sort;
  const shuffle = order === "random" ? [catalogueShuffle()] : [];
  const filters = history.state?.albumFilters || [];
  const [albums, artists] = await Promise.all([
    cataloguePages(player, "albums", layout === "list" ? "tags:lyjaSEksdD" : "tags:lyjaSEks", `sort:${order}`, ...shuffle, ...filters),
    byArtist ? cataloguePages(player, "artists", "role_id:ALBUMARTIST") : [],
  ]);
  if (!albums.length && !filters.length) return { body: empty("No albums yet", "Add music to your music folder and it will be picked up automatically.") };
  const artistKeys = new Map(artists.map((a) => [String(a.id), a.textkey]));
  const key = byArtist ? (a) => artistKeys.get(String(a.artist_id)) : order === "album" ? (a) => a.textkey : null;
  const body = h("div", { class: "album-catalogue", "data-size": store.get("albumSize") || "s" });
  const { toggle, panel } = albumFilters(player);
  body.append(panel);
  if (!albums.length) body.append(h("p", { class: "muted", role: "status" }, "No albums match these filters."));
  if (albums.length && layout === "list") body.append(h("div", { class: "catalogue-row catalogue-columns" },
    ["Album", "Artist", "Year", "Tracks", "Length", "Added"].map((label) => h("span", {}, label))));
  if (shelves) {
    const groups = catalogueGroups(albums, (a) => String(a.artist_id));
    body.append(catalogueIndex([...groups.values()], (group) => key(group[0]), layout, albumArtistShelf));
  } else {
    body.append(catalogueIndex(albums, key, layout, layout === "list" ? albumListRow : albumTile));
  }
  coverBlocks(body);

  const tools = h("div", { class: "catalogue-tools album-tools" },
    h("small", {}, catalogueCount(albums.length, "album")), toggle,
    layout === "grid" ? catalogueChoices("Cover size", body.dataset.size, [["s", "Small covers"], ["m", "Medium covers"], ["l", "Large covers"]], (size) => {
      store.set("albumSize", size);
      body.dataset.size = size;
      body.settle?.();
    }) : null,
    catalogueChoices("Album layout", layout, [["grid", "Cover grid", "grid"], ["list", "Album list", "albumList"], ["shelves", "Group by album artist", "albumShelves"]], (next) => {
      store.set("albumLayout", next);
      if (newest && next === "shelves") location.hash = "#/music/albums";
      else route();
    }),
    shelves ? h("span", {}, "By album artist") : h("select", { class: "inp", "aria-label": "Sort albums", onchange: (e) => {
      store.set("albumSort", e.target.value);
      if (newest) {
        store.set("albumLayout", layout);
        location.hash = "#/music/albums";
      } else route();
    } }, [["album", "By title"], ["artistalbum", "By artist"], ["yearalbum", "By year"], ["new", "Recently added"], ["random", "Shuffled"]]
      .map(([v, l]) => h("option", { value: v, selected: v === sort }, l))));
  return { body, tools };
}

async function artistCatalogue(player) {
  const onlyAlbums = store.get("albumArtistsOnly") !== "0";
  const [artists, albums] = await Promise.all([
    cataloguePages(player, "artists", ...(onlyAlbums ? ["role_id:ALBUMARTIST"] : [])),
    cataloguePages(player, "albums", "tags:Sj", "sort:new"),
  ]);
  const byArtist = catalogueGroups(albums, (a) => String(a.artist_id));
  const visible = onlyAlbums ? artists.filter((a) => byArtist.has(String(a.id))) : artists;
  const tools = h("div", { class: "catalogue-tools" }, h("small", {}, catalogueCount(visible.length, "artist")),
    h("label", { class: "switch" }, h("input", { type: "checkbox", checked: !onlyAlbums, onchange: (event) => {
      store.set("albumArtistsOnly", event.target.checked ? "0" : "1");
      route();
    } }), "Include guest artists"));
  const card = (a) => {
    const own = byArtist.get(String(a.id)) || [];
    const art = own.filter((album) => album.artwork_track_id != null).slice(0, 3);
    return collection(h("div", { class: "catalogue-artist" },
      h("a", { href: `#/artist/${a.id}`, title: a.artist },
        h("span", { class: "catalogue-stack", "aria-hidden": "true" }, art.length ?
          art.map((album) => h("img", { loading: "lazy", src: cover(album.artwork_track_id, 150), alt: "" })) : a.textkey || "♪"),
        h("b", {}, a.artist), h("small", {}, own.length ? catalogueCount(own.length, "album") : "Guest artist"))), a.artist, [`artist_id:${a.id}`, `source:${a.artist}`]);
  };
  return { tools, body: visible.length ? catalogueIndex(visible, (a) => a.textkey, "artists", card) : empty("No artists yet") };
}

const MUSIC_TABS = [["featured", "Featured"], ["albums", "Albums"], ["artists", "Artists"], ["genres", "Genres"], ["years", "Years"], ["playlists", "Playlists"]];
async function musicView(tab) {
  const newest = tab === "new";
  if (newest) tab = "albums";
  if (!MUSIC_TABS.some(([k]) => k === tab)) tab = "featured";
  const P = S.pid;
  const sort = newest ? "new" : store.get("albumSort") || "album";
  let body, tools;
  if (tab === "featured") {
    body = await featuredBody();
    const shelves = $(".featured-shelves", body);
    if (shelves?.childElementCount > 1) tools = h("div", { class: "catalogue-tools recent-layout" },
      h("small", {}, "Recent albums"), shelfLayout("Recent albums", "recentLayout", shelves, "list"));
  } else if (tab === "playlists") {
    body = await savedPlaylistsView();
  } else if (tab === "albums") {
    ({ body, tools } = await albumCatalogue(P, sort, newest));
  } else if (tab === "artists") {
    ({ body, tools } = await artistCatalogue(P));
  } else if (tab === "genres") {
    ({ body, tools } = await genreCatalogue(P));
  } else {
    ({ body, tools } = await yearCatalogue(P));
  }
  return h("div", { class: "music-page" },
    h("div", { class: "head music-head" }, h("h1", {}, "Music"),
      tab === "featured" ? h("div", { class: "music-shortcuts" },
        h("a", { class: "btn quiet small", href: "#/guides", hidden: !S.toursOn }, svgIcon("tours"), "Guides"),
        !christmasLink.hidden ? h("a", { class: "btn quiet small", href: christmasLink.hash }, svgIcon("christmas"), "Christmas") : null) : null,
      h("nav", { class: "seg", "aria-label": "Music" }, MUSIC_TABS.map(([k, l]) => h("a", { href: `#/music/${k}`, "aria-current": k === tab ? "page" : null }, l))),
      tools),
    body);
}

function musicCategory(href, name, preview) {
  const count = preview?.album_count;
  return h("a", { class: "music-category", href, title: name },
    h("span", { class: "category-art" }, (preview?.covers?.length ? preview.covers : [null]).map((track) =>
      h("img", { alt: "", src: cover(track, 150), loading: "lazy" }))),
    h("span", { class: "category-name" }, h("b", {}, name),
      count ? h("small", {}, catalogueCount(count, "album")) : null));
}

async function genreCatalogue(player) {
  const genres = await cataloguePages(player, "genres", "previews:1", catalogueShuffle());
  if (!genres.length) return { body: empty("No genres yet", "Genres appear here when music has genre tags.") };
  const grid = h("div", { class: "genre-grid" });
  const none = h("p", { class: "muted" }, "No genres match your filter.");
  const count = h("small", { role: "status" });
  const query = h("input", { class: "inp", type: "search", placeholder: "Filter genres", "aria-label": "Filter genres",
    value: history.state?.genreFilter || "", oninput: () => {
      history.replaceState({ ...history.state, genreFilter: query.value }, "");
      filter();
    } });
  const sort = h("select", { class: "inp", "aria-label": "Sort genres", onchange: () => {
    store.set("genreSort", sort.value);
    order();
  } }, h("option", { value: "albums" }, "Most albums"),
    h("option", { value: "name", selected: store.get("genreSort") === "name" }, "A–Z"));
  const rows = genres.map(({ id, genre, preview }) => {
    const row = collection(h("div", { class: "genre-pick" },
      musicCategory(`#/artist/genre:${id}/${enc(genre)}`, genre, preview)), genre, [`genre_id:${id}`, `source:${genre}`]);
    return { row, name: genre.toLowerCase(), albums: preview?.album_count || 0 };
  });
  function order() {
    const ordered = sort.value === "albums" ? [...rows].sort((a, b) => b.albums - a.albums) : rows;
    grid.replaceChildren(...ordered.map(({ row }) => row));
  }
  function filter() {
    const text = query.value.trim().toLowerCase();
    let shown = 0;
    for (const { row, name } of rows) {
      row.hidden = !name.includes(text);
      if (!row.hidden) shown++;
    }
    none.hidden = shown !== 0;
    count.textContent = catalogueCount(shown, "genre");
  }
  order();
  filter();
  return { tools: h("div", { class: "catalogue-tools genre-tools" }, count, query, sort), body: h("div", {}, grid, none) };
}

async function yearCatalogue(player) {
  const years = await cataloguePages(player, "years", "previews:1", catalogueShuffle());
  if (!years.length) return { body: empty("No years yet", "Add some music to browse by year.") };
  const decades = catalogueGroups(years, ({ year }) => Math.floor(year / 10) * 10);
  const label = (decade) => decade ? `${decade}s` : "Other years";
  const sections = [...decades].map(([decade, entries]) => h("section", { "data-decade": decade },
    h("div", { class: "head" }, h("h2", {}, label(decade)), decade ? eraMixButton("decade", decade) : null),
    h("div", { class: "year-cards" }, entries.map(({ year, preview }) =>
      collection(musicCategory(`#/artist/year:${year}/${year || "Unknown year"}`, String(year || "Unknown"), preview), String(year), [`year:${year}`, `source:${year}`])))));
  const select = h("select", { class: "inp", "aria-label": "Filter by decade", onchange: () => {
    history.replaceState({ ...history.state, decade: select.value }, "");
    filter();
  } }, h("option", { value: "" }, "All decades"), [...decades.keys()].map((d) =>
    h("option", { value: d, selected: history.state?.decade === String(d) }, label(d))));
  function filter() {
    for (const section of sections) section.hidden = !!select.value && section.dataset.decade !== select.value;
  }
  filter();
  return { body: h("div", { class: "year-list" }, sections),
    tools: decades.size > 1 ? h("div", { class: "catalogue-tools year-tools" }, select) : null };
}

function eraMixButton(period, year) {
  const label = `Best of ${year}${period === "decade" ? "s" : ""} mix`;
  return h("button", { type: "button", class: "btn quiet", title: label, "aria-label": `Play ${label}`, onclick: playBest(label, [`${period}:${year}`]) },
    period === "decade" ? [svgIcon("play"), "Play mix"] : label);
}

// Play a "best of" mix: `params` say what of (year:, decade:, artist_id:, genre_id:).
function playBest(label, params) {
  return act(async (event) => {
    const player = S.pid, button = event.currentTarget;
    if (!player) throw new Error("Choose a player first");
    const guard = await playbackGuard(player);
    if (!guard) return;
    button.disabled = true;
    try {
      await rpc(player, ["bestof", "play", ...guard, ...params]);
      toast(S.status?.keep_queue && S.status?.playlist_tracks ? "Queue protected: added the mix to the end" : `Playing ${label}`);
      await refreshStatus();
    } finally { button.disabled = false; }
  });
}

// ---------------------------------------------------------------- classical
// The Classical section: composers (by period), their works and the
// library's recordings of each, from the server's classical index. Classical
// albums stay in Music too; this is another way into them.
async function refreshClassical() {
  const r = await rpc("", ["classical", "count"]).catch(() => null);
  S.classical = r?.albums || 0;
  S.composerArtists = r?.artists || {};
  document.querySelectorAll('a[href="#/classical"]').forEach((a) => (a.hidden = !S.classical));
}
const CLASSICAL_TABS = [["discover", "Discover"], ["works", "Works"], ["performers", "Performers"], ["albums", "Albums"]];
// Paragraphs of a whole article, its "## Heading" lines as headings.
function articleText(text) {
  return text.split(/\n{2,}/).map((para) => {
    const head = para.match(/^(#{2,4}) (.+)$/);
    return head ? h(head[1].length > 2 ? "h4" : "h3", {}, head[2]) : h("p", {}, para);
  });
}
const composerLife = (c) => [c.life, c.nation].filter(Boolean).join(" · ");
function performerLine(list) {
  if (!list?.length) return null;
  return list.map((p, i) => [i ? ", " : "", p.artist_id ? h("a", { href: `#/artist/${p.artist_id}` }, p.name) : p.name,
    p.role && !/^(orchestra|ensemble)$/i.test(p.role) ? h("span", { class: "muted" }, ` (${p.role})`) : null]);
}
// The eras, oldest first, for grouping composers and filtering works.
const CLASSICAL_ERAS = ["Medieval", "Renaissance", "Baroque", "Classical", "Romantic", "Modern", "Contemporary"];
const workParams = (w) => [`track_id:${w.tracks.join(",")}`, `source:${w.short} · ${w.title}`];
const playWork = (w) => play(workParams(w), "load", `Playing ${w.short}: ${w.title}`);
// Every composer by surname, in columns by era, each era linking to its works.
function eraStrip(composers, works) {
  const by = new Map();
  for (const c of composers) {
    const era = CLASSICAL_ERAS.includes(c.period) ? c.period : "Other";
    if (!by.has(era)) by.set(era, []);
    by.get(era).push(c);
  }
  return h("div", { class: "era-strip" }, [...CLASSICAL_ERAS, "Other"].filter((e) => by.has(e)).map((era) => {
    const n = works.filter((w) => (CLASSICAL_ERAS.includes(w.period) ? w.period : "Other") === era).length;
    return h("section", { class: "era-col" },
      h("a", { class: "era-head", href: `#/classical/works/era:${enc(era)}` }, era, h("small", {}, ` ${catalogueCount(n, "work")}`)),
      h("p", {}, by.get(era).map((c, i) => [i ? " · " : "",
        h("a", { href: `#/composer/${c.id}`, class: c.tracks >= 20 ? "many" : null,
          title: `${[c.name, c.life].filter(Boolean).join(", ")} · ${catalogueCount(c.tracks, "track")}` }, c.short)])));
  }));
}
// A performer's name, linking to their artist page when they have one.
const performerName = (p) => p.artist_id ? h("a", { href: `#/artist/${p.artist_id}` }, p.name) : h("span", {}, p.name);
// A performer in a dense list: who, how many recordings, whose music.
function performerRow(p) {
  return h("li", { class: "performer-row", "data-text": `${p.name} ${p.role || ""} ${p.composers.map((c) => c.short).join(" ")}`.toLowerCase() },
    h("span", {}, performerName(p), p.role && !/^(orchestra|ensemble)$/i.test(p.role) ? h("small", { class: "muted" }, ` ${p.role}`) : null),
    h("small", { class: "muted" }, catalogueCount(p.recordings, "recording"),
      p.composers.length ? [" · ", p.composers.map((c, i) => [i ? ", " : "", h("a", { href: `#/composer/${c.id}` }, c.short)])] : null));
}
// A work in a dense list: play, whose, what, and form and length.
function workRow(w, { composer = true } = {}) {
  return h("li", { class: "work-row", "data-text": `${w.composer} ${w.title} ${w.catalogue || ""}`.toLowerCase() },
    h("button", { class: "ico work-play", type: "button", title: `Play ${w.title}`, "aria-label": `Play ${w.title}`, onclick: () => playWork(w) }, svgIcon("play")),
    h("a", { href: `#/work/${w.id}` }, composer ? h("b", { class: "work-composer" }, w.short) : null, w.title,
      w.essential ? h("span", { class: "essential", title: "One of the composer's best-known works" }, svgIcon("favourite")) : null),
    h("small", { class: "muted" }, [w.recordings > 1 && !composer ? `${w.recordings} recordings` : null, w.form, fmtMs(w.duration_ms)].filter(Boolean).join(" · ")));
}
// A well-known work the library doesn't have, with ways to hear it.
function missingRow(m) {
  return h("li", { class: "work-row missing-work" },
    h("span", { class: "missing-mark", "aria-hidden": "true" }, "+"),
    h("span", { class: "missing-title" }, !m.short ? null : m.composer_id ? h("a", { class: "work-composer", href: `#/composer/${m.composer_id}` }, m.short) : h("b", { class: "work-composer" }, m.short),
      m.title, m.catalogue ? h("small", { class: "muted" }, ` ${m.catalogue}`) : null),
    h("span", { class: "missing-acts" }, h("small", { class: "muted" }, m.form || ""),
      pluginActions("top_track.missing", { artist: m.composer, title: m.title, album: "" }, true)));
}
// From the library: well-known works not played yet first, then the rest
// unplayed, in a different order each time.
function libraryPicks(works, n = 8) {
  const shuffled = [...works].sort(() => Math.random() - 0.5);
  const rank = (w) => (w.plays ? 2 : 0) + (w.essential ? 0 : 1);
  return shuffled.sort((a, b) => rank(a) - rank(b)).slice(0, n);
}
// Not in the library: a few at a time, taking turns between composers so
// one doesn't crowd out the rest. The server lists the likeliest first.
function missingPicks(missing, start, n = 10) {
  const groups = [...catalogueGroups(missing, (m) => m.composer).values()];
  const out = [];
  for (let round = 0; out.length < missing.length; round++) {
    for (const g of groups) if (g[round]) out.push(g[round]);
  }
  const from = start % Math.max(out.length, 1);
  return [...out.slice(from), ...out.slice(0, from)].slice(0, n);
}
function formChips(works, forms, current, era) {
  const counts = new Map(forms.map((f) => [f, works.filter((w) => w.form === f).length]));
  const all = era ? `#/classical/works/era:${enc(era)}` : "#/classical/works";
  return h("nav", { class: "chips form-chips", "aria-label": "Forms" },
    h("a", { class: "chip", href: all, "aria-current": current ? null : "page" }, `All ${works.length}`),
    forms.filter((f) => counts.get(f)).map((f) => h("a", { class: "chip", href: `#/classical/works/${enc(f)}`, "aria-current": f === current ? "page" : null },
      f, h("small", {}, ` ${counts.get(f)}`))));
}
async function classicalView(tab, arg) {
  if (!CLASSICAL_TABS.some(([k]) => k === tab)) tab = "discover";
  const P = S.pid;
  const [r, w, pf] = await Promise.all([rpc(P, ["classical", "home"]), tab === "albums" || tab === "performers" ? null : rpc(P, ["classical", "works"]),
    tab === "discover" || tab === "performers" ? rpc(P, ["classical", "performers"]).catch(() => null) : null]);
  const performers = pf?.performers || [];
  const works = w?.works || [];
  const head = h("div", { class: "head music-head" }, h("h1", {}, "Classical"),
    h("nav", { class: "seg", "aria-label": "Classical" }, CLASSICAL_TABS.map(([k, l]) => h("a", { href: `#/classical/${k}`, "aria-current": k === tab ? "page" : null }, l))));
  if (!r.tracks) return h("div", { class: "classical-page" }, head, empty("No classical music yet",
    "Albums in the Classical folders show here. An admin can move an album from Music with Move to Classical in its ⋯ menu."));
  let body;
  if (tab === "albums") {
    body = grid(r.albums, (a) => albumCollection(a, h("div", { class: "tile" },
      h("a", { class: "tile-link", href: `#/album/${a.id}`, title: a.album },
        h("span", { class: "art" }, h("img", { loading: "lazy", alt: "", src: cover(a.artwork_track_id), srcset: coverSrcset(a.artwork_track_id), sizes: TILE_SIZES })),
        h("b", {}, a.album)),
      h("small", {}, a.composer_count > 3 ? `${a.composers} and others` : a.composers || a.artist))), ["No albums", ""]);
  } else if (tab === "performers") {
    const query = h("input", { class: "inp", type: "search", placeholder: "Filter performers", "aria-label": "Filter performers", value: history.state?.performerFilter || "" });
    const list = h("ul", { class: "performer-list" }, performers.map(performerRow));
    const filter = () => {
      const t = query.value.trim().toLowerCase();
      history.replaceState({ ...history.state, performerFilter: query.value }, "");
      for (const li of list.children) li.hidden = !!t && !li.dataset.text.includes(t);
    };
    query.oninput = filter;
    filter();
    body = h("div", {}, h("div", { class: "catalogue-tools" }, h("small", {}, `${catalogueCount(performers.length, "performer")}, most played first`), query), list);
  } else if (tab === "works") {
    const choice = arg ? decodeURIComponent(arg) : "";
    const era = choice.startsWith("era:") ? choice.slice(4) : null;
    const form = era ? null : choice || null;
    const eraOf = (x) => (CLASSICAL_ERAS.includes(x.period) ? x.period : "Other");
    const shown = works.filter((x) => (!form || x.form === form) && (!era || eraOf(x) === era));
    const query = h("input", { class: "inp", type: "search", placeholder: "Filter works", "aria-label": "Filter works", value: history.state?.workFilter || "" });
    const groups = [...catalogueGroups(shown, (x) => x.composer_id).values()].map((list) => {
      const c = list[0];
      return h("section", { class: "works-group" },
        h("h3", {}, h("a", { href: `#/composer/${c.composer_id}` }, c.short), c.born ? h("small", { class: "muted" }, ` ${c.born}`) : null),
        h("ul", {}, list.map((x) => workRow(x, { composer: false }))));
    });
    const filter = () => {
      const t = query.value.trim().toLowerCase();
      history.replaceState({ ...history.state, workFilter: query.value }, "");
      for (const g of groups) {
        let any = false;
        for (const li of g.querySelectorAll("li")) { li.hidden = !!t && !li.dataset.text.includes(t); any ||= !li.hidden; }
        g.hidden = !any;
      }
    };
    query.oninput = filter;
    filter();
    const eras = [...CLASSICAL_ERAS, "Other"].filter((e) => works.some((x) => eraOf(x) === e));
    body = h("div", {}, h("div", { class: "catalogue-tools" }, h("small", {}, catalogueCount(shown.length, "work")), query),
      h("nav", { class: "chips form-chips", "aria-label": "Eras" }, eras.map((e) =>
        h("a", { class: "chip", href: e === era ? "#/classical/works" : `#/classical/works/era:${enc(e)}`, "aria-current": e === era ? "page" : null }, e))),
      formChips(works, w.forms, form, null), h("div", { class: "works-list" }, groups));
  } else {
    const composers = r.periods.flatMap((p) => p.composers);
    const missing = w?.missing || [];
    const mine = h("ul", { class: "rec-list" }, libraryPicks(works).map((x) => workRow(x)));
    let page = 0;
    const theirs = h("ul", { class: "rec-list" }, missingPicks(missing, 0).map(missingRow));
    const surprise = () => { const pick = libraryPicks(works, 1)[0]; if (pick) playWork(pick); };
    const have = works.filter((x) => x.essential).length;
    body = h("div", { class: "classical-discover" },
      h("div", { class: "bar-row" }, h("button", { class: "btn", type: "button", onclick: surprise }, svgIcon("shuffle"), "Play something new"),
        h("small", { class: "muted" }, `${catalogueCount(composers.length, "composer")}, ${catalogueCount(works.length, "work")}, ${catalogueCount(r.albums.length, "album")}`)),
      h("div", { class: "rec-cols" },
        h("section", {}, h("div", { class: "head" }, h("h2", {}, "From your library"),
          h("button", { class: "btn quiet small", type: "button", onclick: () => mine.replaceChildren(...libraryPicks(works).map((x) => workRow(x))) }, svgIcon("shuffle"), "Others")),
          h("p", { class: "muted rec-note" }, "Well-known works you haven't played come first."), mine),
        missing.length ? h("section", {}, h("div", { class: "head" }, h("h2", {}, "Not in your library yet"),
          h("button", { class: "btn quiet small", type: "button", onclick: () => theirs.replaceChildren(...missingPicks(missing, (page += 10)).map(missingRow)) }, svgIcon("shuffle"), "More")),
          h("p", { class: "muted rec-note" }, `Best-known works by your composers, then others from the same eras. You have ${have} of the ${have + missing.length} Trill knows.`), theirs) : null),
      h("section", {}, h("div", { class: "head" }, h("h2", {}, "Composers")), eraStrip(composers, works),
        composers.some((c) => c.tracks >= 20) ? h("p", { class: "muted rec-note" }, h("b", {}, "Bold"), ": 20 or more tracks in your library.") : null),
      performers.length ? h("section", {}, h("div", { class: "head" }, h("h2", {}, "Top performers"), h("a", { class: "btn quiet small", href: "#/classical/performers" }, "All")),
        h("p", { class: "performer-strip" }, performers.slice(0, 16).map((p, i) => [i ? " · " : "", performerName(p)]))) : null,
      h("section", {}, h("div", { class: "head" }, h("h2", {}, "By form")), formChips(works, w.forms, null, null)));
  }
  return h("div", { class: "classical-page" }, head, body);
}
// A recording of a work: its album, performers and movements, playable as one.
function recordingBlock(rec, { showWork, composerName } = {}) {
  const ids = rec.tracks.map((t) => t.id);
  const params = [`track_id:${ids.join(",")}`, `source:${[composerName, rec.work_title || rec.album].filter(Boolean).join(" · ")}`];
  const songs = h("ol", { class: "list classical-movements" }, rec.tracks.map((t, i) =>
    trackRow({ ...t, album_id: rec.album_id }, () => play([...params, `play_index:${i}`]),
      h("span", { class: "n" }, t.part_no || (rec.tracks.length > 1 ? i + 1 : "")), {})));
  return h("article", { class: "recording" },
    h("a", { class: "recording-art", href: `#/album/${rec.album_id}`, title: rec.album },
      h("img", { loading: "lazy", src: cover(rec.artwork_track_id, 150), srcset: coverSrcset(rec.artwork_track_id, 150), alt: "" })),
    h("div", { class: "recording-main" },
      h("div", { class: "recording-head" },
        h("div", {}, showWork ? h("b", {}, showWork) : null,
          h("p", { class: "recording-who" }, performerLine(rec.performers) || rec.artist || ""),
          h("small", { class: "muted" }, h("a", { href: `#/album/${rec.album_id}` }, rec.album), rec.year ? ` · ${rec.year}` : "",
            ` · ${fmtMs(rec.duration_ms)}`)),
        h("button", { class: "btn quiet small", type: "button", title: "Play this recording", onclick: () => play(params, "load", `Playing ${rec.work_title || rec.album}`) },
          svgIcon("play"), rec.tracks.length > 1 ? "Play work" : "Play")),
      rec.tracks.length > 1 || !showWork ? songs : null));
}
// Wikipedia's summary photo is a small thumbnail: ask for a wide one, and
// fall back to the small one if that doesn't load.
function widePhoto(url) {
  const m = /^(https:\/\/[^/]*wikimedia\.org\/.+\/)\d+px-([^/?]+)(\?.*)?$/.exec(url || "");
  return m ? `${m[1]}1280px-${m[2]}` : url;
}
// A page header over a photo, the name large. The photo stays sharp at its
// own size on the right; a blurred, grained copy fills the rest, so a small
// portrait never looks stretched on a wide screen.
function photoHero(cls, ...content) {
  const blur = h("div", { class: "hero-blur" });
  const sharp = h("div", { class: "hero-photo" });
  const text = h("div", { class: "hero-text" }, ...content);
  const el = h("header", { class: `photo-hero ${cls}` }, blur, sharp, text);
  el.text = text;
  el.setPhoto = (url) => {
    if (!url) return;
    const img = h("img", { alt: "", src: widePhoto(url), referrerpolicy: "no-referrer" });
    img.onerror = () => { if (img.src !== url) img.src = url; };
    img.onload = () => {
      blur.style.backgroundImage = `url("${img.currentSrc.replace(/["\\]/g, encodeURIComponent)}")`;
      el.classList.add("has-photo");
    };
    sharp.replaceChildren(img);
  };
  // Four covers in a square, for something made of many albums.
  el.setMosaic = (urls) => {
    if (urls.length < 4) { el.setPhoto(urls[0]); return; }
    sharp.replaceChildren(h("div", { class: "hero-mosaic" }, urls.slice(0, 4).map((src) => h("img", { alt: "", src }))));
    blur.style.backgroundImage = `url("${urls[0].replace(/["\\]/g, encodeURIComponent)}")`;
    el.classList.add("has-photo");
  };
  return el;
}
// A composer's best-known works (which the library has, and ways to hear
// the rest) and their works in the library, by form, one line each; the
// recordings are on each work's page.
function composerWorks(c) {
  // Their best-known works: which the library has, and ways to hear the rest.
  const ess = c.essentials || [];
  const starred = new Set(ess.map((e) => e.work_id).filter(Boolean));
  const owned = starred.size;
  const essentials = ess.length ? h("section", { class: "composer-section" }, h("h2", {}, "Best-known works"),
    h("p", { class: "muted rec-note" }, owned === ess.length ? `You have all ${ess.length}.` : `You have ${owned} of ${ess.length}.`),
    h("ul", { class: "rec-list essentials-list" }, ess.map((e) => e.work_id
      ? h("li", { class: "work-row have-work" }, h("span", { class: "have-mark", "aria-label": "In your library" }, svgIcon("check")),
        h("a", { href: `#/work/${e.work_id}` }, e.title, e.catalogue ? h("small", { class: "muted" }, ` ${e.catalogue}`) : null), h("small", { class: "muted" }, e.form || ""))
      : missingRow({ ...e, short: "", composer: c.name, composer_id: null })))) : null;
  // Their works in the library, by form, one line each; recordings are on
  // each work's page.
  const rows = c.works.map((w) => ({ id: w.id, title: w.title, catalogue: w.catalogue, short: c.short, composer: c.name, form: w.form,
    essential: starred.has(w.id), recordings: w.recordings.length, tracks: w.recordings[0].tracks.map((t) => t.id), duration_ms: w.recordings[0].duration_ms }));
  const forms = [...new Set(rows.map((w) => w.form || "Other"))].sort((a, b) => (a === "Other") - (b === "Other"));
  const works = h("section", { class: "composer-section" }, h("h2", {}, c.works.length === 1 ? "In your library" : `${c.works.length} works in your library`),
    h("div", { class: "works-list" }, forms.map((f) => h("section", { class: "works-group" }, h("h3", {}, f === "Other" && forms.length === 1 ? "Works" : f),
      h("ul", {}, rows.filter((w) => (w.form || "Other") === f).map((w) => workRow({ ...w, form: null }, { composer: false })))))));
  return { essentials, works };
}
async function composerView(id) {
  const c = await rpc(S.pid, ["classical", "composer", `composer_id:${id}`]);
  const everything = [...c.works.flatMap((w) => w.recordings), ...c.other].flatMap((r) => r.tracks.map((t) => t.id));
  const selection = [`track_id:${everything.join(",")}`, `source:${c.name}`];
  const era = CLASSICAL_ERAS.includes(c.period) ? c.period.toLowerCase() : "other";
  const hero = photoHero(`composer-hero era-${era}`,
      h("p", { class: "crumb" }, h("a", { href: "#/classical" }, "Classical"), c.period ? [" · ", h("a", { href: `#/classical/works/era:${enc(c.period)}` }, `${c.period} era`)] : null),
      h("h1", {}, c.short),
      h("p", { class: "hero-name" }, [c.name !== c.short ? c.name : null, c.life, c.nation].filter(Boolean).join(" · ")),
      h("div", { class: "bar-row" }, playGroup(selection), moreButton(c.name, (close) => [queueActions(selection, close),
          c.artist_id ? selectionFavourite(c.name, [`artist_id:${c.artist_id}`], close) : null]),
        c.artist_id ? pluginActions("artist", { artist: c.name, artist_id: c.artist_id }) : null));
  const bio = h("div", { class: "artist-bio composer-bio" });
  rpc(S.pid, ["classical", "about", `composer_id:${id}`]).then((info) => {
    hero.setPhoto(info?.image);
    if (info?.text) bio.replaceChildren(clampText(info.text, info.url ? h("a", { href: info.url, target: "_blank", rel: "noopener noreferrer" }, `Read more on ${info.source}`) : null));
  }).catch(() => {});
  const { essentials, works } = composerWorks(c);
  const other = c.other.length ? h("section", { class: "composer-section" }, h("h2", {}, "Other pieces"),
    c.other.map((rec) => recordingBlock(rec, { composerName: c.short }))) : null;
  // A composer who is also an artist in the library has this page only (their
  // artist links lead here), so it carries what their artist page would:
  // popular tracks, similar artists, and every album they're on.
  const topBox = h("section", { class: "top-tracks split-side" });
  const relBox = h("section", { class: "related composer-section" });
  const albumsBox = h("div", {}, c.albums.length ? h("section", { class: "composer-section" }, h("h2", {}, "Albums"), grid(c.albums, (a) => albumTile(a), ["", ""])) : null);
  if (c.artist_id) {
    const aid = String(c.artist_id);
    loadTopTracks(topBox, `artist_id:${aid}`, c.name);
    rpc(S.pid, ["artistinfo", `artist_id:${aid}`]).then((info) => {
      const local = info.similar || [];
      const elsewhere = (info.related || []).filter((x) => !x.artist_id).slice(0, 8);
      if (local.length || elsewhere.length) fill(relBox, h("h2", {}, "Similar artists"),
        local.length ? h("div", { class: "chips" }, local.map((x) => h("a", { class: "chip", href: `#/artist/${x.artist_id}`, title: x.why.join(". ") }, x.name))) : null,
        elsewhere.length ? [h("small", { class: "muted related-online" }, `Not in your library${info.related_source ? `, suggested by ${info.related_source}` : ""}:`),
          h("div", { class: "chips" }, elsewhere.map(relatedChip))] : null);
    }).catch(() => {});
    rpc(S.pid, ["albums", 0, 1000, `artist_id:${aid}`, "tags:lyjaSEk", "sort:yearalbum"]).then((r) => {
      const all = r.albums_loop || [];
      if (!all.length) return;
      const own = all.filter((a) => String(a.artist_id) === aid), guest = all.filter((a) => String(a.artist_id) !== aid);
      fill(albumsBox, own.length ? h("section", { class: "composer-section" }, h("h2", {}, "Albums"), grid(own, (a) => albumTile(a), ["", ""])) : null,
        guest.length ? h("section", { class: "composer-section" }, h("h2", {}, "Appears on"), grid(guest, (a) => albumTile(a, `#/album/${a.id}/${aid}`), ["", ""])) : null);
    }).catch(() => {});
  }
  // As on an artist page: the photo header above, their popular tracks down
  // the right where there's room.
  return h("div", { class: "hero-wrap" }, hero, splitPage("artist-page composer-page",
    [h("div", { class: "composer-body" }, bio, essentials, works, other)], topBox, [albumsBox, relBox]));
}
async function workView(id) {
  const w = await rpc(S.pid, ["classical", "work", `work_id:${id}`]);
  const intro = h("section", { class: "split-side album-about work-about" });
  rpc(S.pid, ["classical", "intro", `work_id:${id}`]).then((r) => {
    if (!r?.text) return;
    intro.replaceChildren(h("h2", {}, "About this work"), ...articleText(r.text),
      h("small", { class: "muted" }, r.url ? h("a", { href: r.url, target: "_blank", rel: "noopener noreferrer" }, r.source) : r.source));
  }).catch(() => {});
  const c = w.composer;
  const first = w.recordings[0];
  // The composer's photo is the big art, as on their page; the recordings
  // follow, with the notes on the work down the right where there's room.
  const era = CLASSICAL_ERAS.includes(c.period) ? c.period.toLowerCase() : "other";
  const hero = photoHero(`composer-hero work-hero era-${era}`,
    h("p", { class: "crumb" }, h("a", { href: "#/classical" }, "Classical"), " · ", h("a", { href: `#/composer/${c.id}` }, c.name)),
    h("h1", {}, w.title),
    h("p", { class: "hero-name" }, [c.name, c.life && `(${c.life})`, w.catalogue].filter(Boolean).join(" ")),
    first ? h("div", { class: "bar-row hero-acts" }, h("button", { class: "btn", type: "button", onclick: () =>
      play([`track_id:${first.tracks.map((t) => t.id).join(",")}`, `source:${c.short} · ${w.title}`], "load", `Playing ${w.title}`) },
      svgIcon("play"), w.recordings.length > 1 ? "Play first recording" : "Play")) : null);
  rpc(S.pid, ["classical", "about", `composer_id:${c.id}`]).then((info) => hero.setPhoto(info?.image)).catch(() => {});
  return h("div", { class: "hero-wrap" }, hero, splitPage("work-page", [
    h("h2", {}, w.recordings.length === 1 ? "Recording" : `${w.recordings.length} recordings`),
    w.recordings.map((rec) => recordingBlock({ ...rec, work_title: w.title }, { composerName: c.short })),
  ], intro));
}
// Programme notes: what Now Playing shows for a classical piece, where
// lyrics would be.
async function loadProgrammeNotes(box, cur) {
  const key = `classical\n${cur.id}`;
  if (S.lyrics.id !== key) {
    S.lyrics = { id: key, data: S.classicalNotes?.track_id === Number(cur.id) ? S.classicalNotes : null, intro: null, about: null };
  }
  const n = S.lyrics.data;
  if (!n) return false;
  if (S.lyrics.drawn === box && box.isConnected) return true;
  const c = n.composer;
  const draw = () => {
    if (S.lyrics.id !== key || !box.isConnected) return;
    const moves = n.movements?.length ? h("ol", { class: "notes-movements" }, n.movements.map((m) =>
      h("li", { class: m.current ? "current" : null, "aria-current": m.current ? "true" : null },
        h("span", {}, m.title), h("small", { class: "muted" }, fmt(m.duration))))) : null;
    const intro = S.lyrics.intro?.text ? h("section", { class: "notes-intro" }, h("h3", {}, "About the work"), ...articleText(S.lyrics.intro.text),
      h("small", { class: "muted" }, S.lyrics.intro.url ? h("a", { href: S.lyrics.intro.url, target: "_blank", rel: "noopener noreferrer" }, S.lyrics.intro.source) : S.lyrics.intro.source)) : null;
    const about = S.lyrics.about?.text ? h("section", { class: "notes-intro" }, h("h3", {}, `About ${c.name}`), clampText(S.lyrics.about.text,
      S.lyrics.about.url ? h("a", { href: S.lyrics.about.url, target: "_blank", rel: "noopener noreferrer" }, `Read more on ${S.lyrics.about.source}`) : null)) : null;
    box.className = "lyrics plain notes programme-notes";
    // replaceChildren() would print a null as "null", so leave the gaps out.
    box.replaceChildren(...[
      h("header", { class: "notes-head" },
        c ? h("p", { class: "notes-composer" }, h("a", { href: `#/composer/${c.id}` }, c.name), c.life ? h("span", { class: "muted" }, ` ${c.life}`) : null) : null,
        n.work ? h("h2", {}, h("a", { href: `#/work/${n.work.id}` }, n.work.title)) : null,
        h("p", { class: "muted" }, [c?.period && `${c.period} era`, c?.nation, n.work?.catalogue].filter(Boolean).join(" · ")),
        n.part && !moves ? h("p", {}, n.part) : null),
      moves,
      n.performers?.length ? h("p", { class: "notes-performers" }, h("b", {}, "Performed by "), performerLine(n.performers),
        n.year ? h("span", { class: "muted" }, ` · ${n.year}`) : null) : null,
      n.work?.recordings > 1 ? h("p", {}, h("a", { href: `#/work/${n.work.id}` }, `${n.work.recordings} recordings in your library`)) : null,
      intro, about].filter(Boolean));
    S.lyrics.drawn = box;
  };
  draw();
  if (n.work && !S.lyrics.intro) rpc("", ["classical", "intro", `work_id:${n.work.id}`]).then((r) => { if (S.lyrics.id === key) { S.lyrics.intro = r || {}; draw(); } }).catch(() => {});
  if (c && !S.lyrics.about) rpc("", ["classical", "about", `composer_id:${c.id}`]).then((r) => { if (S.lyrics.id === key) { S.lyrics.about = r || {}; draw(); } }).catch(() => {});
  return true;
}
// Classical albums' pages: each song's composer and work under its title.
function annotateClassicalAlbum(list, id) {
  rpc(S.pid, ["classical", "album", `album_id:${id}`]).then((r) => {
    if (!r?.classical || !list.isConnected) return;
    list.querySelectorAll("li[data-track]").forEach((li) => {
      const x = r.tracks?.[li.dataset.track];
      const col = li.querySelector(".main-col");
      if (!x?.composer || !col || col.querySelector(".classical-credit")) return;
      col.append(h("small", { class: "classical-credit" }, [x.composer, x.work && x.work !== x.part ? x.work : null].filter(Boolean).join(" · ")));
    });
  }).catch(() => {});
}
// Admin: move a music album's folder into the Classical library.
async function classicalMarkChoices(id, close) {
  if (!S.admin) return null;
  const r = await rpc(S.pid, ["classical", "album", `album_id:${id}`]).catch(() => null);
  if (!r?.music) return null;
  return h("button", { onclick: act(async () => {
    close();
    if (!await ask("Move this album's folder into the Classical library? It leaves Music, shuffles and the music DJ, and keeps its plays and details.")) return;
    const { moved } = await rpc(S.pid, ["classical", "move", `album_id:${id}`]);
    toast(moved?.length ? "Moved to Classical" : "Nothing was moved");
    await refreshClassical();
  }) }, "Move to Classical…");
}

async function savedPlaylistsView() {
  if (!S.me) return empty("Sign in to save playlists");
  const { playlists } = await rpc("", ["savedplaylists", "list"]);
  if (!playlists.length) return empty("No saved playlists", "Use Save playlist in the Now Playing queue to keep it here.");
  return h("ul", { class: "saved-playlists" }, playlists.map(({ id, name, count }) =>
    collection(h("li", {}, h("a", { href: `#/playlist/${id}` }, h("b", {}, name),
      h("small", { class: "muted" }, `${count} ${count === 1 ? "item" : "items"}`))),
    name, [`playlist_id:${id}`], close => playlistActions(id, name, close))));
}
function playlistActions(id, name, close) {
  return [
    menuChoice("Restore Without Playing", close, act(async () => {
      const player = S.pid;
      const guard = await playbackGuard(player, [], { canKeep: false, restore: true });
      if (!guard) return;
      const result = await rpc(player, ["savedplaylists", "restore", `id:${id}`, ...guard]);
      toast(result.missing ? `Restored ${result.count} tracks. ${result.missing} unavailable.` : `Restored ${name} to the queue`);
      await refreshStatus();
    })),
    menuChoice("Delete Playlist", close, act(async () => {
      if (!await ask(`Delete the saved playlist “${name}”?`)) return;
      await rpc("", ["savedplaylists", "delete", `id:${id}`]);
      if (location.hash.startsWith("#/playlist/")) location.replace("#/music/playlists");
      else await route();
    })),
  ];
}
async function playlistView(id) {
  const { name, items, missing } = await rpc(S.pid, ["savedplaylists", "items", `id:${id}`]);
  const params = [`playlist_id:${id}`];
  const minutes = Math.round(items.reduce((n, t) => n + (t.duration || 0), 0) / 60);
  // The covers of its first four albums are the big art, as on an album page.
  const hero = photoHero("cover-hero playlist-hero",
    h("p", { class: "crumb" }, h("a", { href: "#/music/playlists" }, "Playlists")),
    h("h1", {}, name),
    h("p", { class: "hero-name" }, [`${items.length} ${items.length === 1 ? "track" : "tracks"}`, minutes ? `${minutes} min` : null,
      missing ? `${missing} unavailable` : null].filter(Boolean).join(", ")),
    h("div", { class: "bar-row hero-acts" }, playGroup(params), moreButton(name, close => [
      queueActions(params, close), selectionFavourite(name, params, close), playlistActions(id, name, close)])));
  const albums = new Map();
  for (const t of items) if (t.album_id && !t.remote && !albums.has(t.album_id)) albums.set(t.album_id, t.id);
  hero.setMosaic([...albums.values()].map((t) => cover(t, albums.size >= 4 ? 450 : 900)));
  return h("div", { class: "hero-wrap" }, hero, h("div", { class: "hero-body" },
    trackList(items, (t, i) => t.book_id
      ? play([`album_id:${t.book_id}`, "book:1", `from_ms:${t.book_ms}`])
      : play([...params, `play_index:${i}`]), {
      numbers: false, meta: true, select: i => [...params, `only:${i}`],
    })));
}

function savePlaylistDialog(player, stamp) {
  const name = h("input", { class: "inp", type: "text", maxlength: 100, required: true, autofocus: true });
  const save = h("button", { type: "submit", class: "btn" }, "Save");
  const dialog = h("dialog", { class: "dlg", "aria-label": "Save playlist", onclose: () => dialog.remove() },
    h("div", { class: "dlg-head" }, h("h2", {}, "Save playlist")),
    h("form", { onsubmit: act(async (event) => {
      event.preventDefault();
      save.disabled = true;
      try {
        await rpc(player, ["savedplaylists", "save", `name:${name.value.trim()}`, ...stamp]);
        dialog.close();
        toast(`Saved ${name.value.trim()} to Music → Playlists`);
      } finally { save.disabled = false; }
    }) },
    h("div", { class: "dlg-body" }, h("label", { class: "field" }, h("span", {}, "Playlist name"), name)),
    h("div", { class: "dlg-foot" }, h("button", { type: "button", class: "btn quiet", onclick: () => dialog.close() }, "Cancel"), save)));
  showDialog(dialog);
}
// The available space between the sidebars determines whether the tracks
// sit beside the details or between the main and late content.
function splitPage(cls, main, side, late = []) {
  return h("div", { class: `split-page ${cls}` },
    h("div", { class: "split-main" }, ...main, ...late.flat().filter(Boolean).map((el) => { el.classList?.add("split-late"); return el; })),
    side);
}
function playGroup(params) {
  return h("span", { class: "play-group", role: "group", "aria-label": "Playback" },
    h("button", { class: "btn pg-play", type: "button", onclick: () => play(params) }, svgIcon("play"), "Play"),
    h("button", { class: "btn pg-more", type: "button", onclick: () => play([...params, "order:shuffle"]) }, svgIcon("shuffle"), "Shuffle"));
}
// "⋯": the less-used actions, in a menu. `items(close)` may be async.
function moreButton(title, items) {
  return h("button", { class: "btn quiet icon-only more-btn", type: "button", title: "More", "aria-label": `More for ${title}`, "aria-haspopup": "menu", "aria-expanded": "false",
    onclick: async (event) => {
      const anchor = event.currentTarget;
      const close = () => $("#moremenu")?.hidePopover();
      const content = (await items(close)).flat(Infinity).filter(Boolean);
      openMoreMenu(anchor, () => content);
    } }, svgIcon("more"));
}
// A main button with a ▾ menu of related actions (a popover, so it closes
// on outside clicks and Escape).
function splitButton(label, main, items) {
  items = items.filter(Boolean);
  const play = h("button", { class: "btn", onclick: main }, svgIcon("play"), h("span", {}, label));
  if (!items.length) return play;
  const menu = h("div", { class: "menu", popover: "" },
    items.map((it) => h("button", { onclick: () => { menu.hidePopover(); it.run(); } }, h("b", {}, it.label), it.note ? h("small", {}, it.note) : null)));
  const caret = h("button", { class: "btn split-caret", "aria-label": "More ways to play", "aria-haspopup": "menu", onclick: () => {
    const r = caret.getBoundingClientRect();
    menu.style.top = `${r.bottom + 6}px`; menu.style.left = `${Math.max(8, Math.min(r.left - 180, window.innerWidth - 300))}px`;
    menu.togglePopover();
  } }, svgIcon("down"));
  return h("span", { class: "split" }, play, caret, menu);
}

// A searchable multi-select dialog. Resolves to the chosen names, or null
// if cancelled.
function pickMany(title, names, chosen) {
  return new Promise((resolve) => {
    const sel = new Set(chosen);
    const list = h("div", { class: "pick-list many" });
    const MAX = 300;
    const draw = (q) => {
      const ql = q.trim().toLowerCase();
      // Chosen first, then matches; long lists show the first few hundred.
      const matches = names.filter((n) => !ql || n.toLowerCase().includes(ql));
      const ordered = [...matches.filter((n) => sel.has(n)), ...matches.filter((n) => !sel.has(n))];
      list.replaceChildren(...ordered.slice(0, MAX).map((n) => h("label", { class: "pick" },
        h("input", { type: "checkbox", checked: sel.has(n) ? true : null, onchange: (e) => (e.target.checked ? sel.add(n) : sel.delete(n)) }), h("span", {}, n))),
        ordered.length > MAX ? h("p", { class: "muted" }, `${ordered.length - MAX} more: type to narrow the list.`) : "",
        !ordered.length ? h("p", { class: "muted" }, "Nothing matches.") : "");
    };
    const search = h("input", { type: "search", class: "inp", placeholder: "Search", oninput: () => draw(search.value) });
    const finish = (v) => { dlg.close(); resolve(v); };
    const dlg = h("dialog", { class: "dlg", "aria-label": title },
      h("div", { class: "dlg-head" }, h("h2", {}, title), search),
      h("div", { class: "dlg-body" }, list),
      h("div", { class: "dlg-foot" }, h("button", { type: "button", class: "btn quiet", onclick: () => finish(null) }, "Cancel"), h("button", { type: "button", class: "btn", onclick: () => finish([...sel].sort((a, b) => a.localeCompare(b))) }, "Done")));
    dlg.addEventListener("close", () => { dlg.remove(); resolve(null); });
    document.body.append(dlg);
    draw("");
    dlg.showModal();
    search.focus();
  });
}

// ---------------------------------------------------------------- people
// Once the household has people, each browser says who's using it (once;
// remembered until "Switch"). Their audiobook places, podcasts and
// favourites follow them from player to player.
function setAdmin(admin) {
  S.admin = !!admin;
  medicPoll();
  askInit();
  announceInit();
}

async function whoIsListening(force) {
  const r = await webFetch("/api/people", { cache: "no-store" }).then((x) => (x.ok ? x.json() : null)).catch(() => null);
  // Unreachable for a moment (a restart, or the phone moving between home
  // and the relay): keep whoever was signed in rather than signing them out.
  if (!r) { S.people ??= []; return; }
  if (r.server_name) $("#server-name").textContent = r.server_name;
  S.canSetPlayers = r.player_settings;
  setAdmin(r.admin);
  S.people = (r.people || []).filter((p) => !mobile || ["admin", "adult"].includes(p.role));
  S.me = S.people.find((p) => p.id === r.me) || null;
  // An agent driving the page (with its token) isn't one of the household.
  if (!S.people.length || (S.me && !force) || r.agent) return;
  await new Promise((done) => {
    const pinBox = h("form", { class: "who-pin", hidden: true });
    const dlg = h("dialog", { class: "dlg who-dlg", "aria-label": "Who's listening?" },
      h("div", { class: "dlg-head" }, h("h2", {}, "Who's listening?")),
      h("div", { class: "dlg-body" },
        h("div", { class: "who-grid" }, S.people.map((p) => h("button", { class: "who-card", onclick: () => choose(p) },
          h("span", { class: "avatar big" }, p.name.slice(0, 1).toUpperCase()), h("b", {}, p.name), h("small", {}, { admin: "Admin", adult: "", child: "" }[p.role] || "")))),
        pinBox));
    const signIn = async (p, pin) => {
      const res = await webFetch("/api/login", { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ user_id: p.id, pin: pin || "" }) }).then((x) => x.json());
      if (res.error) throw new Error(res.error);
      S.me = p;
      S.canSetPlayers = p.role !== "child";
      setAdmin(res.user?.role === "admin" || res.admin);
      dlg.close(); done();
    };
    const choose = (p) => {
      if (!p.has_pin) return act(() => signIn(p))();
      pinBox.hidden = false;
      pinBox.replaceChildren(h("label", {}, `${p.name}'s PIN`), h("input", { class: "inp", name: "pin", type: "password", inputmode: "numeric", autocomplete: "current-password" }), h("button", { class: "btn" }, "Sign in"));
      pinBox.onsubmit = (e) => { e.preventDefault(); act(() => signIn(p, pinBox.pin.value))(); };
      pinBox.pin.focus();
    };
    if (mobile) $(".dlg-body", dlg).append(h("button", { class: "btn quiet", onclick: () => { dlg.close(); done(); mobile.setup(); } }, "Change server"));
    dlg.addEventListener("cancel", (e) => e.preventDefault()); // someone has to be chosen
    showDialog(dlg);
  });
  return true;
}
async function switchPerson() {
  await webFetch("/api/logout", { method: "POST" }).catch(() => {});
  S.me = null;
  setAdmin(false);
  await whoIsListening(true);
  await loadPrefs();
  connectEvents(); refreshStatus(); route();
}

async function peopleTab(house) {
  const data = await api("GET", "/api/people");
  if (data.error) throw new Error(data.error);
  if (!data.admin) throw new Error("Sign in as an admin to manage people");
  const people = data.people;
  const rules = Object.keys(house.profiles || {});
  const recent = (house.callers || []).filter((c) => c.via !== "web");
  const clients = recent.filter((c, i) => recent.findIndex((x) => x.ip === c.ip) === i);
  const roles = { admin: "Admin", adult: "Adult", child: "Child" };
  const columns = ["Name", "Role", "Rule set", "PIN", "Control app IPs", "Favourites", "Actions"];
  const field = (label, input) => {
    input.setAttribute("aria-label", label);
    return h("label", { class: "person-field" }, h("span", {}, label), input);
  };
  const cell = (label, content) => h("div", { class: "person-cell" }, h("span", {}, label), content);
  const button = (label, onclick, style = "quiet") => h("button", { type: "button", class: `btn ${style}`, onclick }, label);
  const actions = (...items) => h("div", { class: "person-actions" }, items);
  const form = (u, close, favorites) => {
    const name = h("input", { class: "inp", name: "pname", value: u?.name || "", required: true });
    const role = h("select", { class: "inp", name: "role", onchange: updateRole },
      Object.entries(roles).map(([value, label]) => h("option", { value, selected: value === (u?.role || (people.length ? "adult" : "admin")) }, label)));
    const profile = h("select", { class: "inp", name: "profile" },
      h("option", { value: "" }, rules.length ? "Choose a rule set" : "Create a rule set first"),
      rules.map((value) => h("option", { value, selected: u?.profile === value }, value)));
    const bookAge = h("input", { class: "inp", type: "number", min: 0, max: 18, step: 1, placeholder: "Use rule set", value: u?.book_age ?? "" });
    const bookAgeField = field("Audiobook listening age", bookAge);
    const pin = h("input", { class: "inp", name: "pin", type: "password", inputmode: "numeric", autocomplete: "new-password",
      placeholder: u?.has_pin ? "Keep PIN" : "Optional" });
    const announce = h("input", { type: "checkbox", name: "announce", checked: (u?.announce ?? true) ? true : null, onchange: () => { announce.dataset.set = "1"; } });
    function updateRole(event) {
      // Adults and admins can announce unless someone says otherwise.
      if (event && !announce.dataset.set) announce.checked = role.value !== "child";
      profile.disabled = role.value !== "child";
      profile.required = !profile.disabled;
      bookAgeField.hidden = bookAge.disabled = profile.disabled;
      pin.required = role.value === "admin" && !u?.has_pin;
      if (!u?.has_pin) pin.placeholder = pin.required ? "Required" : "Optional";
    }
    updateRole();

    const addresses = h("textarea", { class: "inp", rows: 2, placeholder: "One address per line", autocomplete: "off", spellcheck: "false" },
      (u?.control_ips || []).join("\n"));
    const splitAddresses = () => addresses.value.split(/[\s,]+/).filter(Boolean);
    const recentClients = clients.length ? h("select", { class: "inp", "aria-label": "Add a recent control client", onchange: (e) => {
      const ips = splitAddresses();
      if (e.target.value && !ips.includes(e.target.value)) ips.push(e.target.value);
      addresses.value = ips.join("\n");
      e.target.value = "";
    } },
    h("option", { value: "" }, "Add a recent client…"),
    clients.map((c) => h("option", { value: c.ip }, `${c.ip} · ${c.user_agent || (c.via === "cli" ? "Telnet CLI" : "Control app")} · ${ago(c.last_seen)}`))) : null;
    const save = h("button", { class: "btn" }, u ? "Save" : "Add person");
    const error = h("p", { class: "person-error", role: "alert", hidden: true });
    const form = h("form", { id: "person-form", class: "person-row person-form", onsubmit: act(async (e) => {
      e.preventDefault();
      if (save.disabled) return;
      save.disabled = true;
      error.hidden = true;
      const body = { name: name.value, role: role.value, profile: profile.disabled ? "" : profile.value, control_ips: splitAddresses(), announce: announce.checked };
      if (!bookAge.disabled) body.books = { maximum_age: bookAge.value === "" ? null : Number(bookAge.value) };
      if (pin.value) body.pin = pin.value;
      try {
        const result = u ? await api("PUT", `/api/people/${u.id}`, body) : await api("POST", "/api/people", body);
        if (result.error) throw new Error(result.error);
      } catch (e) {
        error.hidden = false;
        error.textContent = e.message;
        return;
      } finally {
        save.disabled = false;
      }
      close();
      if (!S.me || u?.id === S.me.id) await whoIsListening();
      toast(u ? "Saved" : `Added ${body.name}`);
      route();
    }) },
    field("Name", name), field("Role", role), field("Rule set", profile), bookAgeField, field("PIN", pin),
    h("label", { class: "switch person-announce" }, announce, "Can make announcements on players"),
    h("div", { class: "person-addresses" }, field("Control app IPs", addresses), recentClients),
    favorites);
    save.setAttribute("form", form.id);
    form.addEventListener("input", () => { form.closest("dialog").dataset.dirty = "1"; });
    form.foot = h("div", { class: "dlg-foot" }, error, h("button", { type: "button", class: "btn quiet", onclick: close }, "Cancel"), save);
    return form;
  };

  const row = (u) => {
    const item = h("li", { class: "person-entry" });
    const count = h("div", {}, String(u.favorite_count ?? 0));
    const edit = button("Edit", () => openPerson(u, (value) => { count.textContent = value; }));
    edit.setAttribute("aria-label", `Edit ${u.name}`);
    const remove = button("Remove", act(async () => {
      if (!await ask(`Remove ${u.name}? Their audiobook places and podcasts stay in the database but won't be used.`)) return;
      const result = await api("DELETE", `/api/people/${u.id}`);
      if (result.error) throw new Error(result.error);
      if (u.id === S.me?.id) await whoIsListening();
      toast(`Removed ${u.name}`);
      route();
    }), "quiet danger");
    remove.setAttribute("aria-label", `Remove ${u.name}`);
    const summary = h("div", { class: "person-row" },
      cell("Name", h("div", {}, h("b", {}, u.name, S.me?.id === u.id ? " (you)" : ""),
        u.players?.length ? h("small", { class: "muted" }, `Usually on ${u.players.map(playerName).join(", ")}`) : null)),
      cell("Role", roles[u.role]), cell("Rule set", u.profile || "—"), cell("PIN", u.has_pin ? "Set" : "—"),
      cell("Control app IPs", u.control_ips.length
        ? h("div", { class: "person-ips" }, u.control_ips.map((ip) => h("code", {}, ip))) : "—"),
      cell("Favourites", count),
      actions(edit, remove));
    item.append(summary);
    return item;
  };
  const addLabel = people.length ? "Add person" : "Add yourself";
  const openPerson = (u, setCount) => {
    const title = u ? `Edit ${u.name}` : addLabel;
    const list = h("ul", { class: "person-favorites-list" });
    const message = h("p", { class: "muted", role: "status" }, "Loading favourites…");
    const favorites = u ? h("section", { class: "person-favorites" }, h("h3", {}, "Favourites"), message, list) : null;
    const fields = form(u, () => dlg.close(), favorites);
    const dlg = h("dialog", { class: "dlg", "aria-label": title },
      h("div", { class: "dlg-head" }, h("h2", {}, title),
        people.length ? null : h("p", { class: "muted" }, "You'll be the first admin. Admins need a PIN.")),
      h("div", { class: "dlg-body" }, fields), fields.foot);
    dlg.addEventListener("close", () => dlg.remove());
    showDialog(dlg);
    dlg.querySelector("input")?.focus();
    if (!u) return;
    const path = `/api/people/${u.id}/favorites`;
    const renderFavorites = (items) => {
      setCount(items.length);
      message.textContent = items.length ? "" : "No personal favourites.";
      fill(list, items.map((favorite) => {
        const { index, title, url } = favorite;
        const remove = button("Remove", async () => {
          if (!await ask(`Remove "${title}" from ${u.name}'s favourites?`)) return;
          list.inert = true;
          try {
            const result = await api("DELETE", `${path}/${index}`, { title, url });
            if (result.favorites) renderFavorites(result.favorites);
            if (result.error) throw new Error(result.error);
          } catch (e) {
            message.textContent = e.message;
          } finally {
            list.inert = false;
          }
        }, "quiet danger");
        remove.setAttribute("aria-label", `Remove favourite ${title}`);
        return h("li", {}, h("div", {}, h("b", {}, title), title !== url ? h("small", { class: "muted" }, url) : null), remove);
      }));
    };
    api("GET", path).then((result) => {
      if (result.error) throw new Error(result.error);
      renderFavorites(result.favorites);
    }).catch((e) => { message.textContent = e.message; });
  };
  return h("section", { class: "card people-card" },
    h("div", { class: "card-head" }, h("h2", {}, "People"), button(addLabel, () => openPerson())),
    people.length ? h("div", { class: "people-grid" },
      h("div", { class: "person-row people-head", "aria-hidden": "true" }, columns.map((label) => h("span", {}, label))),
      h("ul", {}, people.map(row)),
      h("p", { class: "muted people-note" }, "Link a control app to a listener using a fixed IP or DHCP reservation.")) : null);
}

// ---------------------------------------------------------------- album editor
// Explicit by tags and lyrics ("Auto"), or decided by hand.
// The genre box, with a button that asks the genre providers for suggestions.
function genreField(id, value) {
  const input = h("input", { class: "inp", name: "genre", value: value ?? "", placeholder: "Separate genres with ;" });
  const chips = h("span", { class: "genre-chips" });
  const look = h("button", { class: "btn quiet", type: "button", onclick: act(async () => {
    look.disabled = true; chips.replaceChildren(h("small", { class: "muted" }, "Looking up…"));
    try {
      const r = await api("GET", `/api/albums/${id}/genres`);
      if (!r.genres?.length) { chips.replaceChildren(h("small", { class: "muted" }, r.error || "No genres found")); return; }
      chips.replaceChildren(h("small", { class: "muted" }, `${r.source}:`), ...r.genres.map((g) => h("button", { type: "button", class: "mini", onclick: () => {
        const now = input.value.split(";").map((x) => x.trim()).filter(Boolean);
        if (!now.some((x) => x.toLowerCase() === g.toLowerCase())) input.value = [...now, g].join("; ");
        input.dispatchEvent(new Event("input", { bubbles: true }));
      } }, `+ ${g}`)), h("button", { type: "button", class: "mini", onclick: () => { input.value = r.genres.join("; "); input.dispatchEvent(new Event("input", { bubbles: true })); } }, "Use all"));
    } finally { look.disabled = false; }
  }) }, "Look up");
  return h("label", { class: "ed-field" }, h("span", {}, "Genre"), h("span", { class: "genre-row" }, input, look), chips);
}

// Explicit: a tick box. Left alone it follows the tags and lyrics; ticking
// or unticking it marks the song by hand.
function explicitBox(t) {
  const auto = t.explicit_mark == null;
  const on = auto ? !!t.explicit : t.explicit_mark;
  const why = auto ? (t.explicit_reason ? `From ${t.explicit_reason}` : "From the tags and lyrics") : "Marked by hand";
  return h("label", { class: "explicit-box", title: why },
    h("input", { type: "checkbox", name: "explicit", checked: on ? true : null, "data-was": on ? "1" : "0", "aria-label": `Explicit (${why.toLowerCase()})` }),
    auto ? null : h("button", { type: "button", class: "linkish", name: "explicit-auto", title: "Go back to the tags and lyrics", onclick: (e) => { e.preventDefault(); e.currentTarget.dataset.reset = "1"; e.currentTarget.textContent = "Auto on save"; } }, "Auto"));
}

// Album edits the server couldn't write to the files. The library has them
// already, and the server keeps trying.
const unsavedText = (f) => {
  const what = !f.cover ? "the old details" : f.details ? "the old details or cover" : "the old cover";
  const where = f.cover && !f.details && f.paths.length === 1 ? "The music folder still has" : f.paths.length === 1 ? "One file still has" : `${f.paths.length} files still have`;
  return `${where} ${what}. ${f.error}. Trill keeps your changes and will try again.`;
};
function unsavedButtons(f, then) {
  const send = (action) => act(async () => {
    const r = await api("POST", `/api/tag-edits/${action}`, { paths: f.paths });
    if (!r.ok) throw new Error(r.error || "That didn't work");
    toast(action === "retry" ? "Trying again" : "Changes discarded");
    await then(action);
  });
  return h("span", { class: "bar-row" },
    h("button", { type: "button", class: "mini", onclick: send("retry") }, "Try again"),
    h("button", { type: "button", class: "mini", onclick: async (e) => await ask(`Discard your changes to “${f.title}”? Trill goes back to what the files have.`) && send("discard")(e) }, "Discard changes"));
}
// The same, on the album's or book's own page. Looks again while files are
// still being written, so a failure just after saving shows here too.
function unsavedNote(id) {
  const box = h("div", { hidden: true });
  if (!S.admin || mobile?.demo) return box;
  let looks = 0;
  const look = async () => {
    const r = await api("GET", "/api/tag-edits").catch(() => null);
    const f = r?.failed?.find((x) => String(x.album_id) === String(id));
    box.hidden = !f;
    box.replaceChildren(...(f ? [h("div", { class: "card", role: "status" }, h("p", { class: "warn" }, unsavedText(f)),
      unsavedButtons(f, (action) => { if (action === "discard") return route(); looks = 0; setTimeout(look, 1500); }))] : []));
    if (r?.waiting && looks++ < 20 && (box.isConnected || looks < 3)) setTimeout(look, 3000);
  };
  look();
  return box;
}

// Edits the album's details in the library; the server then writes them into
// the files. Also uploads cover art. The details come from the library, so
// neither opening nor saving waits for a file; the Series field suggests the
// series already in the library.
// Each fingerprint may have several conflicting recording credits. No defaults.
async function fileSingletons(id, saved) {
  const d = await api("GET", `/api/albums/${id}/details`);
  if (d.error) throw new Error(d.error);
  if (d.album.kind !== "music") throw new Error("Only music can be filed as singletons");
  if (!await ask(`File all ${d.tracks.length} songs from “${d.album.title}” as singletons?\n\nThis clears album, disc and track numbers and sets the album artist to Various Artists. Each song keeps its title, artist and year. Files stay in place.`)) return;
  const result = await api("PUT", `/api/albums/${id}/details`, {
    album: { album: "", album_artist: "Various Artists", track: 0, disc: 0 },
  });
  if (!result.ok) throw new Error(result.error || "Could not save that");
  toast(`Filed ${result.files} songs as singletons`);
  await saved(result.album_id);
}

// Choose lyrics by hand, for one song or each song on an album. Every song is
// looked up afresh; nothing changes until Save. `tracks` are {id, title}.
function lyricsDialog(heading, tracks) {
  const one = tracks.length === 1;
  const picks = new Map(); // track id -> option id, or null for no lyrics
  const status = h("small", { class: "muted", role: "status" });
  const save = h("button", { type: "button", class: "btn", disabled: true }, "Save");
  let busy = false, looked = 0;
  const update = () => {
    save.disabled = busy || !picks.size;
    bestAll && (bestAll.disabled = busy || looked < tracks.length);
    if (picks.size) dialog.dataset.dirty = "1"; else delete dialog.dataset.dirty;
    if (busy) return;
    status.textContent = looked < tracks.length ? (one ? "Looking up lyrics…" : `Looked up ${looked} of ${tracks.length} songs…`)
      : picks.size && !one ? `${picks.size} ${picks.size === 1 ? "song" : "songs"} to change` : "";
  };
  const songs = tracks.map((t) => {
    const now = h("small", {}, "Waiting…");
    const list = h("div", { class: "lyric-options", role: "radiogroup", "aria-label": `Lyrics for ${t.title}` });
    const box = one ? h("section", {}, now, list)
      : h("details", {}, h("summary", {}, h("b", {}, t.title), now), list);
    const song = { t, box, find, best: null };
    let search = 0;
    async function find(q) {
      const turn = ++search;
      now.textContent = "Looking up…";
      const r = await api("GET", `/api/tracks/${t.id}/lyrics${q ? `?q=${enc(q)}` : ""}`).catch((e) => ({ error: e.message }));
      if (turn !== search) return;
      if (r.error) {
        now.textContent = r.error;
        list.replaceChildren(h("button", { type: "button", class: "mini", onclick: () => find(q) }, "Try again"));
        return;
      }
      picks.delete(t.id); update();
      const options = [...r.options, { id: null, current: !r.options.some((o) => o.current) }];
      const about = (o) => o.id === null ? "No lyrics" : [o.timed ? "Timed" : "Not timed", o.explicit ? "explicit words" : null].filter(Boolean).join(", ");
      const pick = (o) => {
        if (o.current) picks.delete(t.id); else picks.set(t.id, o.id);
        now.textContent = o.current ? `Now: ${about(o)}` : `Change to: ${[about(o), o.album].filter(Boolean).join(", ")}`;
        update();
      };
      const off = (o) => {
        const s = o.duration_ms && r.duration_ms ? Math.round((o.duration_ms - r.duration_ms) / 1000) : 0;
        return Math.abs(s) > 2 ? `${Math.abs(s)} seconds ${s > 0 ? "longer" : "shorter"}` : null;
      };
      const rows = options.map((o) => {
        const input = h("input", { type: "radio", name: `lyrics-${t.id}`, checked: o.current ? true : null, onchange: () => pick(o) });
        if (o.best) song.best = () => { input.checked = true; pick(o); };
        if (o.id === null) return h("div", { class: "lyric-option" }, h("label", {}, input, h("span", {}, h("b", {}, "No lyrics"))));
        const words = h("p", { class: "lyric-words clamped" }, o.text);
        const more = h("button", { type: "button", class: "linkish", onclick: () => { more.textContent = words.classList.toggle("clamped") ? "Show all" : "Show less"; } }, "Show all");
        const name = [o.title, o.artist].filter(Boolean).join(", ");
        const same = o.title && o.title.toLowerCase() === r.title.toLowerCase() && o.artist.toLowerCase() === r.artist.toLowerCase();
        return h("div", { class: "lyric-option" },
          h("label", {}, input, h("span", {},
            h("b", {}, o.current ? "Current lyrics" : o.earlier ? "Used before" : o.best ? "Best match" : o.album || name || o.source, o.explicit ? [" ", explicitMark()] : null),
            h("small", {}, [o.timed ? "Timed" : "Not timed", same ? null : name, o.current || o.best ? o.album : null, off(o), o.source].filter(Boolean).join(" · ")))),
          words, o.text.split("\n").length > 4 ? more : null);
      });
      const term = h("input", { class: "inp", type: "search", value: q || [r.artist, r.title].filter(Boolean).join(" "), "aria-label": "Search for lyrics" });
      list.replaceChildren(...(r.problem ? [h("p", { class: "warn" }, r.problem)] : []), ...rows,
        h("form", { class: "cv-search", onsubmit: (e) => { e.preventDefault(); find(term.value.trim()); } }, term, h("button", { class: "btn quiet", type: "submit" }, "Search")));
      now.textContent = `Now: ${about(options.find((o) => o.current))}`;
    }
    return song;
  });
  const bestAll = one ? null : h("button", { type: "button", class: "btn quiet", disabled: true, onclick: () => songs.forEach((s) => s.best?.()) }, "Use best matches");
  const dialog = h("dialog", { class: "dlg dlg-wide lyric-choice", "aria-label": "Choose lyrics", onclose: () => dialog.remove() },
    h("div", { class: "dlg-head" }, h("h2", {}, "Choose lyrics"), h("small", {}, heading)),
    h("div", { class: "dlg-body" }, songs.map((s) => s.box)),
    h("div", { class: "dlg-foot" }, status, bestAll, h("button", { type: "button", class: "btn quiet", onclick: () => dialog.close() }, "Cancel"), save));
  save.onclick = act(async () => {
    busy = true;
    const total = picks.size;
    let done = 0;
    await inBackground(dialog, "Saving lyrics…", async () => { try {
      for (const [id, choice] of [...picks]) {
        const r = await api("PUT", `/api/tracks/${id}/lyrics`, { choice });
        if (!r.ok) throw new Error(`${tracks.find((t) => t.id === id).title}: ${r.error || "Couldn't save the lyrics"}`);
        picks.delete(id); done++;
      }
      toast(total === 1 ? "Lyrics changed" : `Lyrics changed for ${total} songs`);
    } finally {
      busy = false; update();
      // Now Playing may be showing the old words.
      if (done && $("#lyrics")) { S.lyrics.id = null; loadLyrics(S.status?.playlist_loop?.[0]); }
    } });
  });
  showDialog(dialog); update();
  // Two songs at a time, until they're all done or the dialog closes.
  const waiting = [...songs];
  const work = async () => { while (waiting.length && dialog.open) { await waiting.shift().find(); looked++; update(); } };
  for (let i = 0; i < 2; i++) work();
}

async function identifyAlbum(id, saved) {
  const d = await api("GET", `/api/albums/${id}/details`);
  if (d.error) throw new Error(d.error);
  const changes = new Map(), scans = [], buttons = [];
  const summary = h("small", { class: "muted", role: "status" });
  const save = h("button", { type: "button", class: "btn", disabled: true }, "Save selected");
  const scan = h("button", { type: "button", class: "btn quiet" }, "Identify all");
  const list = h("div", { class: "dlg-body" });
  const dialog = h("dialog", { class: "dlg dlg-wide identify", "aria-label": "Identify by audio",
    onclose: () => { list.querySelectorAll("audio").forEach((a) => a.pause()); dialog.remove(); } },
    h("div", { class: "dlg-head" }, h("h2", {}, "Identify by audio"), h("small", {}, d.album.title, " · ", d.tracks.length, " tracks")),
    list, h("div", { class: "dlg-foot" }, summary, h("button", { class: "btn quiet", onclick: () => dialog.close() }, "Cancel"), save));
  list.append(h("p", {}, "Trill sends a fingerprint and duration to AcoustID. Audio stays here. A high score can still have conflicting credits. Choose the recordings you recognise."),
    h("div", { class: "bar-row" }, scan, h("small", { class: "muted" }, "Saving changes only the selected artists and titles.")));
  let busy = false;
  function update() {
    save.disabled = busy || !changes.size;
    buttons.forEach((b) => b.disabled = busy);
    if (changes.size) dialog.dataset.dirty = "1"; else delete dialog.dataset.dirty;
    if (!busy) summary.textContent = changes.size + " selected";
  }
  async function run(tasks) {
    busy = true; update(); scan.textContent = "Stop";
    try {
      for (const [i, task] of tasks.entries()) {
        if (!dialog.open || scan.dataset.stop) break;
        summary.textContent = `Identifying ${i + 1} of ${tasks.length}…`;
        if (!await task()) break;
      }
    } finally {
      busy = false; delete scan.dataset.stop; scan.textContent = "Identify all"; update();
    }
  }
  for (const t of d.tracks) {
    const choices = h("div", { class: "identify-options" });
    const audio = h("audio", { controls: true, preload: "none", src: `/api/mobile/v1/media/${t.id}`,
      onplay: () => list.querySelectorAll("audio").forEach((other) => { if (other !== audio) other.pause(); }) });
    const identify = h("button", { type: "button", class: "mini", onclick: () => run([lookup]) }, "Identify");
    buttons.push(identify);
    const error = h("small", { role: "status" });
    list.append(h("section", {}, h("div", { class: "bar-row" }, h("div", { class: "grow" },
      h("b", {}, t.title), h("small", { class: "muted" }, t.artist)), identify),
      h("details", {}, h("summary", {}, "Listen · ", t.file), audio), error, choices));
    async function lookup() {
      if (choices.childElementCount) return true;
      error.textContent = "Identifying…";
      try {
        const r = await api("POST", `/api/medic/identify/${t.id}`);
        if (r.error) throw new Error(r.error);
        if (!r.matches.length) { error.textContent = "No matching recording found."; return true; }
        error.textContent = `${fmt(r.seconds)} · ${r.matches.length === 1 ? "One candidate" : r.matches.length + " candidates · check the artist"}`;
        const option = (m) => h("label", {}, h("input", { type: "radio", name: "match-" + t.id, checked: !m,
          onchange: () => {
            if (m) changes.set(t.id, { id: t.id, title: m.title, artist: m.artist });
            else changes.delete(t.id);
            update();
          } }), m ? h("span", {}, h("b", {}, m.artist, " — ", m.title),
          h("small", { class: "muted" }, [`${(100 * m.score).toFixed(1)}% audio match`, m.sources && `${m.sources} source${m.sources === 1 ? "" : "s"}`, m.seconds && fmt(m.seconds), ...m.releases].filter(Boolean).join(" · "))) : "Keep current tags");
        choices.append(option(null));
        for (const m of r.matches) choices.append(h("div", { class: "bar-row" }, option(m),
          h("a", { href: "https://musicbrainz.org/recording/" + enc(m.id), target: "_blank", rel: "noopener noreferrer" }, "MusicBrainz ↗")));
        identify.hidden = true;
        return true;
      } catch (e) {
        error.textContent = e.message;
        if (e.message.includes("TRILL_ACOUSTID_")) error.append(" ", h("a", {
          href: e.message.includes("USER_KEY") ? "https://acoustid.org/api-key" : "https://acoustid.org/new-application",
          target: "_blank", rel: "noopener noreferrer" }, "Get an AcoustID key ↗"));
        return !/key|AcoustID|install|fpcalc/i.test(e.message);
      }
    }
    scans.push(lookup);
  }
  scan.onclick = () => { if (busy) { scan.dataset.stop = "1"; scan.textContent = "Stopping…"; } else run(scans); };
  save.onclick = act(async () => {
    const tracks = [...changes.values()];
    if (!tracks.length || !await ask(`Change the artist and title of ${tracks.length} selected song${tracks.length === 1 ? "" : "s"}?`)) return;
    await inBackground(dialog, "Saving…", async (here) => {
      const result = await api("PUT", `/api/albums/${id}/details`, { tracks });
      if (!result.ok) throw new Error(result.error || "Could not save changes");
      toast(`Updated ${result.files} song${result.files === 1 ? "" : "s"}`);
      if (here()) saved();
    });
  });
  update();
  showDialog(dialog);
}

async function editAlbum(id, onSaved) {
  const d = await api("GET", `/api/albums/${id}/details`);
  if (d.error) throw new Error(d.error);
  const a = d.album, book = a.kind === "audiobook";
  let albumId = id;
  const field = (name, label, value, attrs = {}) => h("label", { class: "ed-field" }, h("span", {}, label), h("input", { class: "inp", name, value: value ?? "", ...attrs }));
  // The cover: click it to change it (its own dialog, saved straight away).
  const preview = h("img", { src: cover(d.tracks[0]?.id, 300), alt: "" });
  const refreshCover = () => { preview.src = cover(d.tracks[0]?.id, 300); };
  const coverBtn = h("button", { type: "button", class: "ed-cover-btn", title: "Change the cover", "aria-label": "Change the cover", onclick: () => coverDialog(id, a, refreshCover) }, preview, h("span", {}, "Change"));
  const rows = d.tracks.map((t) => h("tr", { "data-id": t.id },
    h("td", {}, h("input", { class: "inp num", name: "track", value: t.track || "", inputmode: "numeric", "aria-label": "Track number" })),
    h("td", {}, h("input", { class: "inp", name: "title", value: t.title, "aria-label": "Title" })),
    h("td", {}, h("input", { class: "inp", name: "artist", value: t.artist, "aria-label": book ? "Author or narrator" : "Artist" })),
    h("td", {}, h("input", { class: "inp num", name: "disc", value: t.disc || "", inputmode: "numeric", "aria-label": "Disc" })),
    book ? null : h("td", {}, explicitBox(t))));
  // A book asks for each part's author only when they differ, and for discs
  // only when there are several.
  const authors = h("input", { type: "checkbox", checked: new Set(d.tracks.map((t) => t.artist)).size > 1 || /^various\b/i.test(a.album_artist || "") });
  const discs = h("input", { type: "checkbox", checked: d.tracks.some((t) => Number(t.disc) > 1) });
  const columns = () => {
    form.classList.toggle("one-author", book && !authors.checked);
    form.classList.toggle("one-disc", !discs.checked);
  };
  authors.onchange = discs.onchange = columns;
  const form = h("form", { class: `dlg-body ed${book ? " ed-book" : ""}` },
    h("div", { class: "ed-top" },
      coverBtn,
      h("div", { class: "ed-fields" },
        field("album", book ? "Title" : "Album", a.title),
        field("album_artist", book ? "Author" : "Album artist", a.album_artist),
        field("year", "Year", a.year, { inputmode: "numeric" }),
        genreField(id, a.genre),
        book ? field("minimum_age", "Minimum age", a.age_rating?.minimum_age, { type: "number", min: 0, max: 18, step: 1, placeholder: "Unrated", title: "Sets the age band and the exact minimum age for playback" }) : null,
        a.age_rating?.source ? h("small", { class: "muted" }, a.age_rating.source_url
          ? h("a", { href: a.age_rating.source_url, target: "_blank", rel: "noopener noreferrer" }, a.age_rating.source) : a.age_rating.source) : null,
        book ? h("div", { class: "ed-pair" }, field("series", "Series", a.series, { placeholder: "None", list: "ed-series-names", autocomplete: "off" }),
          h("datalist", { id: "ed-series-names" }, (a.known_series || []).map((name) => h("option", { value: name }))),
          field("series_part", "Number", a.series_part, { inputmode: "numeric", style: "max-width:90px" })) : null,
        book ? null : h("label", { class: "switch" }, h("input", { type: "checkbox", name: "compilation", checked: a.compilation ? true : null }), "Compilation (various artists)"),
        book ? h("label", { class: "switch" }, authors, "Parts by different authors") : null,
        h("label", { class: "switch" }, discs, "Several discs"))),
    h("table", { class: "ed-tracks" }, h("thead", {}, h("tr", {}, h("th", {}, "#"), h("th", {}, "Title"), h("th", {}, book ? "Author" : "Artist"), h("th", {}, "Disc"), book ? null : h("th", {}, "Explicit"))), h("tbody", {}, rows)));
  columns();
  const status = h("span", { class: "muted" }, "Changes show at once. Trill then writes them into the files.");
  const dlg = h("dialog", { class: "dlg dlg-wide ed-dlg", "aria-label": "Edit album" },
    h("div", { class: "dlg-head" }, h("h2", {}, book ? "Edit book details" : "Edit album details")),
    form,
    h("div", { class: "dlg-foot" }, status,
      h("button", { class: "btn quiet", onclick: () => dlg.close() }, "Cancel"),
      h("button", { class: "btn", onclick: act(async () => {
        if (!form.reportValidity()) return;
        await inBackground(dlg, "Saving…", async (here) => {
          const f = new FormData(form);
          const changed = (k, was) => { const v = String(f.get(k) ?? "").trim(); return v === String(was ?? "").trim() ? undefined : v; };
          const album = { album: changed("album", a.title), album_artist: changed("album_artist", a.album_artist), year: changed("year", a.year), genre: changed("genre", a.genre) };
          if (book) { album.series = changed("series", a.series); album.series_part = changed("series_part", a.series_part); }
          if (!book) { const c = !!form.compilation.checked; if (c !== !!a.compilation) album.compilation = c; }
          const tracks = [];
          for (const [i, tr] of rows.entries()) {
            const t = d.tracks[i], q = (n) => tr.querySelector(`[name=${n}]`).value.trim();
            const e2 = { id: t.id };
            if (q("title") !== t.title) e2.title = q("title");
            if (q("artist") !== t.artist) e2.artist = q("artist");
            // One author for the whole book: the parts follow it.
            else if (book && !authors.checked && album.album_artist && t.artist === a.album_artist) e2.artist = album.album_artist;
            if (Number(q("track") || 0) !== Number(t.track || 0)) e2.track = Number(q("track") || 0);
            if (Number(q("disc") || 0) !== Number(t.disc || 0)) e2.disc = Number(q("disc") || 0);
            if (Object.keys(e2).length > 1) tracks.push(e2);
          }
          for (const [i, tr] of rows.entries()) {
            const box = tr.querySelector("[name=explicit]"), reset = tr.querySelector("[name=explicit-auto]")?.dataset.reset, t = d.tracks[i];
            if (!box) continue;
            const changed = box.checked !== (box.dataset.was === "1");
            if (!changed && !reset) continue;
            const r = await api("PUT", `/api/tracks/${t.id}/explicit`, { explicit: changed ? box.checked : null });
            if (!r.ok) throw new Error(r.error || "Couldn't mark the song");
          }
          if (Object.values(album).some((v) => v !== undefined) || tracks.length) {
            const r = await api("PUT", `/api/albums/${albumId}/details`, { album, tracks });
            if (r.error) throw new Error(r.error);
            albumId = r.album_id ?? albumId;
          }
          const age = book ? changed("minimum_age", a.age_rating?.minimum_age) : undefined;
          if (age !== undefined) {
            const r = await api("PUT", `/api/books/${albumId}/age-rating`, { minimum_age: age === "" ? null : Number(age) });
            if (!r.ok) throw new Error(r.error || "Couldn't save the age rating");
          }
          toast("Saved");
          if (onSaved) { await onSaved(albumId); return; }
          if (!here()) return;
          location.hash = `#/${book ? "book" : "album"}/${albumId}`;
          route();
        });
      }) }, "Save")));
  // Paste an image anywhere in the editor: open the cover dialog with it.
  dlg.addEventListener("paste", (e) => {
    const item = [...(e.clipboardData?.items || [])].find((i) => i.kind === "file" && i.type.startsWith("image/"));
    if (item) { e.preventDefault(); coverDialog(id, a, refreshCover, item.getAsFile()); }
  });
  dlg.addEventListener("close", () => dlg.remove());
  form.addEventListener("input", () => (dlg.dataset.dirty = "1"));
  showDialog(dlg);
}

// Change an album's cover: online options, the previous cover, or an image
// pasted, dropped or chosen. "Use this cover" saves it at once.
// `saveOnClose`: closing the dialog (Done, Escape, Back) keeps what was
// chosen, for working through a list of albums.
function coverDialog(id, a, onSaved, initialFile, saveOnClose) {
  let chosen = null, saved = false; // chosen: { file } or { url } or { restore: true }
  const big = h("img", { class: "cv-preview", src: (document.querySelector(".ed-cover-btn img") || document.querySelector(".hero img"))?.src || "/imageproxy/none", alt: "" });
  const use = h("button", { class: "btn", disabled: true }, "Use this cover");
  const select = (c, src, card) => {
    chosen = c; big.src = src; use.disabled = false;
    dlg.querySelectorAll(".cover-opt").forEach((x) => x.setAttribute("aria-pressed", String(x === card)));
  };
  const useFile = (file) => { if (file && file.type.startsWith("image/")) select({ file }, URL.createObjectURL(file), null); };
  const pick = h("input", { type: "file", accept: "image/*", hidden: true, onchange: () => useFile(pick.files[0]) });
  const online = h("div", { class: "cover-options" }, h("p", { class: "muted" }, "Searching…"));
  const previous = h("div", { class: "cover-options" });
  if (a.has_previous_cover) {
    const src = `/api/albums/${id}/cover/previous?t=${Date.now()}`;
    const card = h("button", { type: "button", class: "cover-opt", onclick: () => select({ restore: true }, src, card) }, h("img", { src, alt: "" }), h("small", {}, "Previous cover"));
    previous.append(card);
  }
  // Search online; the words can be changed (only for this search, not the tags).
  const term = h("input", { class: "inp", type: "search", value: [a.album_artist && a.album_artist !== "Various Artists" ? a.album_artist : null, a.title].filter(Boolean).join(" "), "aria-label": "Search for covers" });
  let searchNo = 0;
  const search = (q) => { const n = ++searchNo; online.replaceChildren(h("p", { class: "muted" }, "Searching…"));
  api("GET", `/api/albums/${id}/cover/options${q ? `?q=${enc(q)}` : ""}`).then((r) => {
    if (n !== searchNo) return;
    const opts = r.options || [];
    online.replaceChildren(...(opts.length ? opts.map((o) => {
      const img = h("img", { src: o.thumb, alt: "", loading: "lazy" });
      const card = h("button", { type: "button", class: "cover-opt", title: `${o.title}, ${o.artist}${o.year ? `, ${o.year}` : ""} (${o.source})`, onclick: () => select({ url: o.url }, o.thumb, card) },
        img, h("small", {}, `${o.source}${o.year ? `, ${o.year}` : ""}`));
      img.onerror = () => card.remove();
      return card;
    }) : [h("p", { class: "muted" }, "Nothing found online. Try different words above.")]));
  }).catch(() => online.replaceChildren(h("p", { class: "muted" }, "Couldn't search online right now."))); };
  search();
  const searchForm = h("form", { class: "cv-search", onsubmit: (e) => { e.preventDefault(); search(term.value.trim()); } }, term, h("button", { class: "btn quiet", type: "submit" }, "Search"));
  const drop = h("div", { class: "cv-drop", tabindex: 0 }, "Paste an image, drop one here, or ", h("button", { type: "button", class: "linkish", onclick: () => pick.click() }, "choose a file"), pick);
  drop.addEventListener("dragover", (e) => { e.preventDefault(); drop.classList.add("over"); });
  drop.addEventListener("dragleave", () => drop.classList.remove("over"));
  drop.addEventListener("drop", (e) => { e.preventDefault(); drop.classList.remove("over"); useFile(e.dataTransfer.files[0]); });
  const save = async () => {
      let r;
      if (chosen.restore) r = await api("POST", `/api/albums/${id}/cover/restore`);
      else if (chosen.file) r = await webFetch(`/api/albums/${id}/cover`, { method: "POST", headers: { "content-type": chosen.file.type || "application/octet-stream" }, body: chosen.file }).then((x) => x.json());
      else r = await webFetch(`/api/albums/${id}/cover`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ url: chosen.url }) }).then((x) => x.json());
      if (r.error || r.ok === false) throw new Error(r.error || "Couldn't save the cover");
      saved = true; toast("Cover changed"); coversChanged(r.covers); onSaved();
  };
  use.onclick = act(async () => {
    await inBackground(dlg, "Saving the cover…", save);
  });
  if (saveOnClose) { use.textContent = "Done"; use.disabled = false; use.onclick = () => dlg.close(); }
  const dlg = h("dialog", { class: "dlg dlg-wide", "aria-label": "Change the cover" },
    h("div", { class: "dlg-head" }, h("h2", {}, "Change the cover")),
    h("div", { class: "dlg-body cv-body" },
      h("div", { class: "cv-left" }, big, drop),
      h("div", { class: "cv-right" },
        h("h3", {}, "Online"), searchForm, online,
        a.has_previous_cover ? [h("h3", {}, "Previous"), previous] : null)),
    h("div", { class: "dlg-foot" }, saveOnClose ? null : h("button", { class: "btn quiet", onclick: () => dlg.close() }, "Cancel"), use));
  dlg.addEventListener("paste", (e) => {
    const item = [...(e.clipboardData?.items || [])].find((i) => i.kind === "file" && i.type.startsWith("image/"));
    if (item) { e.preventDefault(); e.stopPropagation(); useFile(item.getAsFile()); }
  });
  dlg.addEventListener("close", () => { dlg.remove(); if (saveOnClose && chosen && !saved) act(save)(); });
  if (a.title) dlg.querySelector(".dlg-head h2").textContent = `Cover for ${a.title}`;
  showDialog(dlg);
  if (initialFile) useFile(initialFile);
}

// `only`: arriving from an artist's page at a compilation (their id), or from
// a genre's page (`genre:<id>`, with its name as `label`), show just the songs
// that match first (with a way to see the whole album).
async function albumView(id, only, label, showAll) {
  const P = S.pid, genre = only?.startsWith("genre:");
  const [al, tr, mine] = await Promise.all([rpc(P, ["albums", 0, 1, `album_id:${id}`, "tags:lyjaSEdk"]), rpc(P, ["titles", 0, 500, `album_id:${id}`, "tags:adtiaSWE", "sort:tracknum"]),
    only ? rpc(P, ["titles", 0, 500, `album_id:${id}`, genre ? `genre_id:${only.slice(6)}` : `artist_id:${only}`, "tags:a"]) : null]);
  const a = al.albums_loop?.[0];
  if (!a) return empty("That album isn't available", "It may have been removed, or it's blocked for this player.");
  const all = tr.titles_loop;
  const mineIds = new Set((mine?.titles_loop || []).map((t) => t.id));
  const filtered = mineIds.size && mineIds.size < all.length && !showAll;
  const tracks = all;
  const total = tracks.reduce((s, t) => s + (t.duration || 0), 0);
  const songs = trackList(tracks, (t, i) => play([`album_id:${id}`, `play_index:${i}`, "restart:1"]), { numbers: !a.singletons, meta: tracks.some((t) => t.artist && t.artist !== a.artist), only: filtered ? mineIds : null, mark: mineIds.size < all.length ? mineIds : null });
  if (!a.singletons) rpc(P, ["albumpopularity", `album_id:${id}`]).then((r) => popularityBars(songs, r?.tracks)).catch(() => {});
  if (S.classical && !a.singletons) annotateClassicalAlbum(songs, id);
  // An introduction (album.nfo, else a data provider), filled in when it arrives.
  const about = h("div", { class: "album-about" });
  if (!a.singletons) rpc(P, ["albuminfo", `album_id:${id}`]).then((r) => {
    if (!r?.text) return;
    // Whole articles mark their sections with "## Heading" lines.
    about.replaceChildren(h("h2", {}, "About this album"),
      ...r.text.split(/\n{2,}/).map((para) => {
        const head = para.match(/^(#{2,4}) (.+)$/);
        return head ? h(head[1].length > 2 ? "h4" : "h3", {}, head[2]) : h("p", {}, para);
      }),
      h("small", { class: "muted" }, r.url ? h("a", { href: r.url, target: "_blank", rel: "noopener noreferrer" }, r.source) : r.source));
  }).catch(() => {});
  // Facts and credits, put together from the providers in the order set in Plugins.
  const facts = h("div", { class: "album-facts" });
  const credits = h("div", { class: "album-credits" });
  if (!a.singletons) rpc(P, ["albumdetails", `album_id:${id}`]).then((d) => {
    if (!d || !Object.keys(d).length) return;
    const longDate = (s) => /^\d{4}-\d{2}-\d{2}$/.test(s) ? new Date(`${s}T12:00:00`).toLocaleDateString(undefined, { day: "numeric", month: "long", year: "numeric" }) : s;
    const rows = [
      ["Released", d.released && longDate(d.released)],
      ["Label", d.label && [d.label, d.catalogue ? h("span", { class: "muted" }, ` · ${d.catalogue}`) : null]],
      ["Format", d.format], ["Country", d.country],
      ["Styles", [...(d.styles || []), ...(d.genres || [])].filter((g, i, all) => all.indexOf(g) === i).join(", ")],
      ["Rating", d.rating && `${Number(d.rating.average).toFixed(1)} out of ${d.rating.of || 5} from ${d.rating.votes} people on ${d.sources?.rating || "Discogs"}`],
    ].filter(([, v]) => v && (!Array.isArray(v) || v.length));
    const named = Object.entries(d.urls || {});
    const from = named.length ? h("small", { class: "muted" }, "From ", ...named.flatMap(([name, url], i) => [i ? (i === named.length - 1 ? " and " : ", ") : "",
      h("a", { href: url, target: "_blank", rel: "noopener noreferrer" }, name)])) : null;
    if (rows.length) facts.replaceChildren(...[h("dl", {}, rows.flatMap(([k, v]) => [h("dt", {}, k), h("dd", {}, v)])), d.credits?.length ? null : from].filter(Boolean));
    // The people who made the record first; sleeve design, photos and management last.
    const weight = (role) => { const r = role.toLowerCase();
      return /^(co-)?produc/.test(r) ? 0 : /writ|compos|lyrics|song/.test(r) ? 1 : /vocal|perform|featur/.test(r) ? 2
        : /mix|record|engineer|master|program|arrang/.test(r) ? 4 : /art|design|photo|illustr|manage|lacquer|liner|layout|a&r|cut by|legal|admin/.test(r) ? 5 : 3; };
    const sorted = (d.credits || []).map((c, i) => [weight(c.role), i, c]).sort((x, y) => x[0] - y[0] || x[1] - y[1]).map((x) => x[2]);
    if (sorted.length) credits.replaceChildren(h("h2", {}, "Credits"),
      h("dl", {}, sorted.flatMap((c) => [h("dt", {}, c.role), h("dd", {}, c.names.join(", "))])),
      d.sources?.credits ? h("small", { class: "muted" }, "Credits from ", d.urls?.[d.sources.credits] ? h("a", { href: d.urls[d.sources.credits], target: "_blank", rel: "noopener noreferrer" }, d.sources.credits) : d.sources.credits,
        named.length > 1 ? [". Facts also from ", named.filter(([n]) => n !== d.sources.credits).map(([n]) => n).join(" and ")] : null) : from || "");
  }).catch(() => {});
  // Admins can see where each song is on disk, to sort out duplicates and
  // strays. Closed until asked for; the server only tells admins.
  const files = S.admin ? h("details", { class: "album-files" }, h("summary", {}, "Files")) : null;
  files?.addEventListener("toggle", async () => {
    if (!files.open || files.dataset.loaded) return;
    files.dataset.loaded = "1";
    const r = await api("GET", `/api/albums/${id}/files`).catch((e) => ({ error: e.message }));
    if (r.error) { files.append(h("p", { class: "muted" }, r.error)); delete files.dataset.loaded; return; }
    const discs = new Set(r.files.map((f) => f.disc)).size > 1;
    files.append(h("ol", {}, r.files.map((f) => h("li", {},
      h("span", { class: "muted" }, f.track ? `${discs ? `${f.disc}-` : ""}${f.track}. ` : ""), f.title,
      h("code", { title: `${(f.size / 1048576).toFixed(1)} MB` }, f.path)))));
  });
  // The cover is the big art: the title, artist and buttons go over it, full width.
  const hero = photoHero("cover-hero album-hero", h("h1", {}, a.album),
        h("p", { class: "hero-name" }, a.artist_id ? h("a", { href: `#/artist/${a.artist_id}` }, a.artist) : a.artist, [a.year || null, `${tracks.length} songs`, `${Math.round(total / 60)} min`].filter(Boolean).map((x) => `, ${x}`).join(""),
          a.explicit_songs && a.explicit_songs < tracks.length ? [", ", albumExplicitMark(a), ` ${a.explicit_songs} explicit`] : null),
        albumGuideLinks(id, "album-awards"),
        h("div", { class: "bar-row hero-acts" },
          playGroup([`album_id:${id}`]),
          moreButton(a.album, async (close) => [
            queueActions([`album_id:${id}`], close),
            favouriteOption("album", [`album_id:${id}`], a.album)(close),
            mobile?.downloadButton("album", id, a.album),
            !a.singletons && !mobile?.demo && h("button", { onclick: () => { close(); editAlbum(id); } }, "Edit album details"),
            canChooseLyrics() && all.length && h("button", { onclick: () => { close(); lyricsDialog(a.album, all); } }, "Choose lyrics…"),
            !a.singletons ? await classicalMarkChoices(id, close) : null,
            S.admin && !a.singletons && !filtered && h("button", { onclick: act(async () => {
              close();
              await fileSingletons(id, (next) => location.replace(`#/album/${next}`));
            }) }, "File as singletons…"),
            S.admin && h("button", { onclick: () => { close(); location.hash = "#/medic/scan/" + id; } }, "Scan and fix in Medic"),
            S.admin && h("button", { onclick: act(async () => { close(); await identifyAlbum(id, route); }) }, "Identify by audio"),
            ...(await placeActions("album")).map((pa) => h("button", { title: `${pa.label} (${pa.plugin_name})`,
              onclick: () => { close(); runPluginAction(pa, { artist: a.artist, album: a.album, album_id: id, year: a.year || "" }); } },
              pa.label, h("small", {}, `${pa.plugin_name} plugin`))),
            S.admin && !a.singletons ? [h("hr"), h("button", { onclick: act(async () => {
              close();
              if (!await ask(`Remove ${a.album} from the library? Its files will be moved to the removed-albums folder.`)) return;
              const entry = entryKey();
              const result = await api("POST", `/api/albums/${id}/remove`, {});
              if (!result.ok) throw new Error(result.error || "Could not remove the album");
              if (history.state?.k === entry) {
                if (history.state.albumHasBack) history.back();
                else location.replace("#/music/albums");
              }
              toast(`Moved ${a.album} out of the library`);
            }) }, "Remove album…", h("small", {}, "Moves its files to the removed-albums folder"))] : null,
          ])));
  const showCover = () => { if (a.artwork_track_id != null) hero.setPhoto(cover(a.artwork_track_id, 900)); };
  showCover();
  // Admins change the cover from the header.
  if (S.admin && !a.singletons) hero.append(h("button", { type: "button", class: "btn quiet hero-cover-edit", onclick: act(async () => {
    const d = await api("GET", `/api/albums/${id}/details`);
    if (d.error) throw new Error(d.error);
    coverDialog(id, d.album, showCover);
  }) }, "Change cover"));
  return h("div", { class: "hero-wrap" }, hero, splitPage("album-page", [
    unsavedNote(id),
    filtered ? h("div", { class: "bar-row", style: "margin-bottom:12px" },
      h("span", { class: "muted" }, `Showing ${mineIds.size} of ${all.length} songs, the ones ${genre ? `tagged ${decodeURIComponent(label || "with this genre")}` : `with ${mine.titles_loop[0]?.artist || "this artist"}`}.`),
      h("button", { class: "btn quiet", onclick: async () => view.replaceChildren(await albumView(id, only, label, true)) }, "Show the whole album")) : null,
  ], h("section", { class: "split-side album-songs" }, songs), [albumGuideLinks(id, "album-guides"), facts, about, credits, files].filter(Boolean)));
}
// How popular each song is, as a faint bar behind its row (like Top tracks),
// once the scores arrive: the list never waits for them.
function popularityBars(list, scores) {
  const values = Object.values(scores || {}).filter((n) => n > 0);
  if (values.length < 2) return;
  const lo = Math.min(...values), hi = Math.max(...values);
  if (hi <= lo) return;
  list.querySelectorAll("li[data-track]").forEach((li) => {
    const n = scores[li.dataset.track];
    if (!(n > 0)) return;
    li.style.setProperty("--pop", (0.08 + 0.92 * (n - lo) / (hi - lo)).toFixed(3));
    li.title = "Bar: how popular it is, against the album's other songs";
  });
}
async function artistView(id, label) {
  const P = S.pid;
  let filter, title;
  if (id.startsWith("genre:")) { filter = `genre_id:${id.slice(6)}`; title = decodeURIComponent(label || "Genre"); }
  else if (id.startsWith("year:")) { filter = `year:${id.slice(5)}`; title = decodeURIComponent(label || "Year"); }
  else {
    filter = `artist_id:${id}`;
    title = null;
  }
  const r = await rpc(P, ["albums", 0, 1000, filter, "tags:lyjaSEk", filter.startsWith("artist") ? "sort:yearalbum" : "sort:album"]);
  if (!title) title = r.albums_loop.find((a) => String(a.artist_id) === id)?.artist || await (async () => {
    // A song's credit can name several people: use this artist's own name.
    const t = (await rpc(P, ["titles", 0, 1, filter, "tags:aS"])).titles_loop?.[0];
    return t?.artist_credits?.find(([cid]) => String(cid) === id)?.[1] || t?.artist;
  })() || "Artist";
  const isArtist = filter.startsWith("artist");
  // Various Artists isn't anyone: no introduction, top tracks or similar artists.
  const someone = isArtist && !/^various artists$/i.test(title.trim());
  // Bio, top tracks and related artists come from outside services: the
  // page shows straight away and these fill in when they arrive.
  const bioBox = h("div", { class: "artist-bio" });
  const heroBox = h("div", { class: "hero-slot" });
  const worksBox = h("div", { class: "artist-works" });
  const topBox = h("section", { class: "top-tracks split-side" });
  const relBox = h("section", { class: "related" });
  const missingBox = h("div", { class: "records-missing" });
  // Other names they go by (so outside services' names find them).
  const akaBox = h("p", { class: "aka muted" });
  const showAka = (list) => {
    const edit = S.admin ? h("button", { class: "linkish", onclick: () => aliasDialog(id, title, list, showAka) }, list.length ? "Edit" : "Add another name") : null;
    akaBox.replaceChildren(...(list.length ? ["Also known as ", ...list.flatMap((x, i) => [i ? ", " : "", h("span", { title: x.source ? `Matched by ${x.source}` : null }, x.name)]), edit ? " · " : ""] : []), edit || "");
  };
  if (someone) {
    rpc(P, ["artistinfo", `artist_id:${id}`]).then((info) => {
      showAka(info.aliases || []);
      // With a photo, the name and buttons go over it, full width.
      if (info.image) {
        const hero = photoHero("artist-hero");
        hero.text.append(head);
        heroBox.replaceChildren(hero);
        hero.setPhoto(info.image);
      }
      if (info.bio) bioBox.replaceChildren(clampText(info.bio, info.bio_url ? h("a", { href: info.bio_url, target: "_blank", rel: "noopener" }, `Read more on ${info.bio_source}`) : null));
      // Similar artists from the library itself, then a few more suggested
      // online that aren't in the library.
      const local = info.similar || [];
      const elsewhere = (info.related || []).filter((x) => !x.artist_id).slice(0, 8);
      if (local.length || elsewhere.length) fill(relBox, h("h3", {}, "Similar artists"),
        local.length ? h("div", { class: "chips" }, local.map((x) => h("a", { class: "chip", href: `#/artist/${x.artist_id}`, title: x.why.join(". ") }, x.name))) : null,
        elsewhere.length ? [h("small", { class: "muted related-online" }, `Not in your library${info.related_source ? `, suggested by ${info.related_source}` : ""}:`),
          h("div", { class: "chips" }, elsewhere.map(relatedChip))] : null);
    }).catch(() => {});
    // A composer too: their works, as on their Classical page, above the albums.
    rpc(P, ["classical", "for_artist", `artist_id:${id}`]).then((c) => {
      if (!c?.works?.length) return;
      const { essentials, works } = composerWorks(c);
      fill(worksBox, works, essentials,
        h("p", { class: "muted" }, h("a", { href: `#/composer/${c.id}` }, `${c.short} in Classical`),
          c.other?.length ? `, with ${catalogueCount(c.other.reduce((n, r) => n + r.tracks.length, 0), "other piece")}` : null));
    }).catch(() => {});
    loadTopTracks(topBox, `artist_id:${id}`, title);
    rpc(P, ["artistalbums", `artist_id:${id}`]).then((r) => fill(missingBox, ...recordsSection(r, title, true))).catch(() => {});
  }
  // Their own albums, then everything they appear on (compilations, other
  // artists' records).
  const own = isArtist ? r.albums_loop.filter((a) => String(a.artist_id) === id) : r.albums_loop;
  const guest = isArtist ? r.albums_loop.filter((a) => String(a.artist_id) !== id) : [];
  const tile = (a) => albumTile(a, id.startsWith("genre:") ? `#/album/${a.id}/${id}/${enc(title)}`
    : isArtist && String(a.artist_id) !== id ? `#/album/${a.id}/${id}` : undefined);
  const selection = [filter, `source:${title}`];
  const head = h("div", { class: "head" }, h("h1", {}, title),
      h("div", { class: "bar-row" }, playGroup(selection), moreButton(title, close => [queueActions(selection, close), selectionFavourite(title, selection, close)]),
        filter.startsWith("year:") && Number(id.slice(5)) > 0 ? eraMixButton("year", Number(id.slice(5))) : null,
        isArtist ? pluginActions("artist", { artist: title, artist_id: id }) : null));
  const albums = [
    someone ? worksBox : null,
    isArtist && own.length ? h("h2", {}, "Albums") : null,
    own.length || !guest.length ? grid(own, tile, ["No albums", "Nothing here is playable on this player."]) : null,
    guest.length ? [h("h2", {}, "Appears on"), grid(guest, tile, ["", ""])] : null,
    someone ? missingBox : null];
  // Artists: name, bio and similar artists, then albums, with the top tracks
  // down the right (their heading level with the name). Stacked, the top
  // tracks come before the albums, as before.
  if (someone) return h("div", { class: "hero-wrap" }, heroBox, splitPage("artist-page", [head, akaBox, h("div", { class: "about" }, bioBox, relBox)], topBox, albums));
  // A genre, a year or Various Artists: four of its covers as the big art,
  // the name and buttons over them, the albums underneath.
  const arts = r.albums_loop.filter((a) => a.artwork_track_id != null).map((a) => a.artwork_track_id);
  if (!arts.length) return h("div", {}, head, ...albums.flat());
  const crumb = id.startsWith("genre:") ? ["#/music/genres", "Genres"] : id.startsWith("year:") ? ["#/music/years", "Years"] : null;
  const hero = photoHero("cover-hero collection-hero",
    crumb ? h("p", { class: "crumb" }, h("a", { href: crumb[0] }, crumb[1])) : null, head,
    h("p", { class: "hero-name" }, catalogueCount(r.albums_loop.length, "album")));
  hero.text.append(head.lastChild);
  // Spread across the list, so the art isn't just the first row of tiles again.
  const picks = arts.length >= 4 ? [0, 1, 2, 3].map((i) => arts[Math.floor((arts.length * (2 * i + 1)) / 8)]) : arts;
  hero.setMosaic(picks.map((t) => cover(t, picks.length >= 4 ? 450 : 900)));
  return h("div", { class: "hero-wrap" }, hero, h("div", { class: "hero-body" }, ...albums.flat().filter(Boolean)));
}
// Edit the other names an artist goes by.
function aliasDialog(id, name, list, onSaved) {
  let names = list.map((x) => ({ ...x }));
  const rows = h("ul", { class: "alias-list" });
  const draw = () => rows.replaceChildren(...names.map((x, i) => h("li", {},
    h("span", {}, x.name), x.source ? h("small", { class: "muted" }, ` from ${x.source}`) : null,
    h("button", { class: "mini", type: "button", "aria-label": `Remove ${x.name}`, onclick: () => { names.splice(i, 1); draw(); } }, "Remove"))));
  const input = h("input", { class: "inp", placeholder: "Another name, as other services spell it", "aria-label": "Another name" });
  const add = (e) => {
    e?.preventDefault();
    const v = input.value.trim();
    if (v && !names.some((x) => x.name.toLowerCase() === v.toLowerCase())) names.push({ name: v, source: "" });
    input.value = ""; draw(); input.focus();
  };
  const save = h("button", { class: "btn", onclick: act(async () => {
    if (input.value.trim()) add();
    const r = await api("PUT", `/api/artists/${id}/aliases`, { aliases: names });
    if (r.error) throw new Error(r.error);
    toast("Saved"); onSaved(r.aliases || []); dlg.close();
  }) }, "Save");
  const dlg = h("dialog", { class: "dlg", "aria-label": `Other names for ${name}` },
    h("div", { class: "dlg-head" }, h("h2", {}, `Other names for ${name}`)),
    h("div", { class: "dlg-body" },
      h("p", { class: "muted" }, "Names other services use for this artist, so their suggestions and lists find them here. Saved in the artist's artist.nfo too."),
      rows, h("form", { class: "bar-row", onsubmit: add }, input, h("button", { class: "btn quiet", type: "submit" }, "Add"))),
    h("div", { class: "dlg-foot" }, h("button", { class: "btn quiet", onclick: () => dlg.close() }, "Cancel"), save));
  dlg.addEventListener("close", () => dlg.remove());
  draw();
  showDialog(dlg);
  input.focus();
}
// An artist's top tracks into `topBox` (ours playable, the rest marked missing).
// An artist's chart: "Best known" (all-time listeners, or a composer's
// recognised works) by default, with "Popular now" (this month's plays) a
// tap away. Either one alone shows without the switch.
async function loadTopTracks(topBox, who, title) {
  // Both charts are asked for at once; "Popular now" is often ready first.
  const asks = {};
  const get = (best) => asks[best] ??= rpc(S.pid, ["toptracks", who, ...(best ? ["chart:best"] : [])]).catch(() => ({ items: [] }));
  get(false);
  const charts = {};
  const show = async (best) => {
    charts[best] ??= await get(best);
    if (!charts[best].items?.length) {
      if (best && !("false" in charts)) return show(false);
      return;
    }
    const other = !best;
    if (!(other in charts)) charts[other] = { pending: get(other).then((t) => { charts[other] = t; if (t.items?.length) show(best); }) };
    const both = !!charts[other].items?.length;
    fillTopTracks(topBox, charts[best], title, { best, toggle: both ? show : null });
  };
  // Best known can take seconds the first time an artist is looked up: if
  // it isn't here soon and Popular now is, open on that. Best known joins the
  // switch when it arrives.
  const late = new Promise((done) => setTimeout(done, 500)).then(() => get(false)).then((t) => t.items?.length ? false : get(true).then(() => true));
  return show(await Promise.race([get(true).then(() => true), late]));
}

function fillTopTracks(topBox, t, title, opts = {}) {
  const items = t.items || [];
  if (!items.length) return;
  const name = opts.best ? "Best known" : opts.toggle ? "Popular now" : "Top tracks";
  const have = items.filter((i) => i.track_id);
  const list = h("ol", { class: "list tops with-track-art" });
  // Popularity as a faint bar behind each row, from the least popular
  // song in the list to the most (Deezer's scores sit close together).
  const scores = items.map((i) => i.plays).filter((n) => n > 0);
  const lo = Math.min(...scores), hi = Math.max(...scores);
  const pop = (i) => i.plays > 0 && hi > lo ? `--pop: ${(0.08 + 0.92 * (i.plays - lo) / (hi - lo)).toFixed(3)}` : null;
  const lead = (i) => h("span", { class: "track-rank" }, h("span", { class: "n" }, String(i.rank)), i.track_id ? trackThumbnail(i.track_id) : null);
  // A whole work plays all its parts.
  const ids = (i) => i.parts?.length ? i.parts : [i.track_id];
  const all = have.flatMap(ids);
  const params = [`track_id:${all.join(",")}`, `source:${title} · ${name}`];
  function missing(i) {
    const ctx = { artist: title, title: i.title, album: i.album || "" };
    const label = h("button", { type: "button", class: "main-col", disabled: true, title: "Not in your library" },
      h("b", {}, i.explicit ? [explicitMark(), " "] : null, i.title), h("small", {}, i.album || "Not in your library"));
    const actions = h("span", { class: "bar-row" });
    placeActions("top_track.missing").then(list => {
      if (!list.length) return;
      const click = e => playChoices(e.currentTarget, i.title, list.map(a => [a.label, () => runPluginAction(a, ctx)]));
      label.disabled = false;
      label.onclick = click;
      actions.append(miniBtn("play", "Play", click, `Options for ${i.title}`));
    });
    return h("li", { class: "missing", style: pop(i) }, lead(i), label, h("span", { class: "d" }), actions);
  }
  list.append(...items.map((i) => i.track_id
    ? trackRow({ ...i, id: i.track_id, album: i.parts?.length ? `${i.parts.length} parts · ${i.local_album}` : i.local_album },
        () => play([...params, `play_index:${all.indexOf(i.track_id)}`]), lead(i), { meta: true, style: pop(i), selection: [`track_id:${ids(i).join(",")}`] })
    : missing(i)));
  topBox.replaceChildren(
    h("div", { class: "head" }, h("h2", {}, opts.toggle ? "Top tracks" : name),
      opts.toggle ? h("div", { class: "seg tight chart-seg", role: "group", "aria-label": "Chart" },
        [[true, "Best known"], [false, "Popular now"]].map(([b, l]) => h("button", { type: "button", "aria-pressed": String(b === !!opts.best), onclick: () => b !== !!opts.best && opts.toggle(b) }, l))) : null,
      have.length ? h("button", { class: "btn quiet", onclick: () => play(params, "load", `Playing ${title}'s ${name.toLowerCase()}`) }, `Play ${opts.toggle ? "these" : "top tracks"} (${all.length})`) : null),
    list,
    t.source ? h("p", { class: "muted chart-source" }, opts.best ? `All-time, from ${t.source}.` : `From ${t.source}.`) : null,
    ...(items.length > 5 ? [h("button", { class: "linkish", "aria-expanded": "false", onclick: (e) => {
      const button = e.currentTarget, expand = button.getAttribute("aria-expanded") === "false";
      button.setAttribute("aria-expanded", String(expand));
      button.textContent = expand ? "Show fewer" : `Show all ${items.length}`;
    } }, `Show all ${items.length}`)] : []));
}

// An artist's records from a data provider. `missingOnly`: just those the
// library doesn't have (their page already shows ours).
function recordsSection(r, artist, missingOnly) {
  const all = (r.albums || []).filter((x) => !missingOnly || !x.album_id);
  if (!all.length) return [];
  const main = all.filter((x) => x.type === "album" || x.type === "ep");
  const rest = all.filter((x) => !main.includes(x));
  const tile = (x) => releaseTile(x, artist);
  const restGrid = h("div", { class: "grid", hidden: true }, rest.map(tile));
  return [h("h2", {}, missingOnly ? "Not in your library" : "Records"),
    h("p", { class: "muted records-note" }, `From ${r.source}.`),
    main.length ? grid(main, tile, ["", ""]) : null,
    rest.length ? [h("button", { class: "linkish records-more", onclick: (e) => { restGrid.hidden = !restGrid.hidden; e.target.textContent = restGrid.hidden ? `Show ${rest.length} singles and compilations` : "Hide singles and compilations"; } }, `Show ${rest.length} singles and compilations`), restGrid] : null];
}
const RELEASE_KIND = { ep: "EP", single: "Single", compilation: "Compilation" };
function releaseTile(x, artist) {
  const year = (x.released || "").slice(0, 4);
  const inner = [h("span", { class: "art" }, x.cover ? h("img", { src: x.cover, alt: "", loading: "lazy", referrerpolicy: "no-referrer" }) : h("span", { class: "no-art" })), h("b", {}, x.title)];
  return h("div", { class: x.album_id ? "tile" : "tile release-missing" },
    x.album_id ? h("a", { class: "tile-link", href: `#/album/${x.album_id}` }, inner)
      : x.url ? h("a", { class: "tile-link", href: x.url, target: "_blank", rel: "noopener", title: "Open it on the provider's site" }, inner) : h("div", { class: "tile-link" }, inner),
    h("small", {}, x.explicit ? [explicitMark(), " "] : null, [year, RELEASE_KIND[x.type]].filter(Boolean).join(" · ")),
    x.album_id ? null : pluginActions("album.missing", { artist, album: x.title, year }, true));
}

// An artist the library has nothing by: what they've made, from outside services.
async function outsideArtistView(name) {
  const P = S.pid;
  const info = await rpc(P, ["artistinfo", `artist:${name}`]);
  if (info.artist_id) { location.replace(`#/artist/${info.artist_id}`); return h("div"); }
  const topBox = h("section", { class: "top-tracks split-side" });
  const recordsBox = h("div", {}, h("p", { class: "muted" }, "Looking up their records…"));
  loadTopTracks(topBox, `artist:${name}`, name);
  rpc(P, ["artistalbums", `artist:${name}`]).then((r) => {
    const parts = recordsSection(r, name, false);
    recordsBox.replaceChildren(...(parts.length ? parts.flat().filter(Boolean) : [h("p", { class: "muted" }, "No records found for them.")]));
  }).catch(() => recordsBox.replaceChildren());
  const bio = info.bio ? h("div", { class: "artist-bio" },
    clampText(info.bio, info.bio_url ? h("a", { href: info.bio_url, target: "_blank", rel: "noopener" }, `Read more on ${info.bio_source}`) : null)) : null;
  const rel = info.related || [];
  const head = h("div", { class: "head" }, h("h1", {}, name),
    h("div", { class: "bar-row" }, h("span", { class: "muted" }, "Not in your library"), pluginActions("related_artist.missing", { artist: name })));
  const relBox = rel.length ? h("section", { class: "related" }, h("h3", {}, "Similar artists"), h("div", { class: "chips" }, rel.slice(0, 16).map(relatedChip))) : null;
  if (!info.image) return splitPage("artist-page", [head, h("div", { class: "about" }, bio, relBox)], topBox, [recordsBox]);
  const hero = photoHero("artist-hero", head);
  hero.setPhoto(info.image);
  return h("div", { class: "hero-wrap" }, hero, splitPage("artist-page", [h("div", { class: "about" }, bio, relBox)], topBox, [recordsBox]));
}
// A similar artist: ours link to their page, others to what they've made.
function relatedChip(x) {
  return x.artist_id ? h("a", { class: "chip", href: `#/artist/${x.artist_id}` }, x.name)
    : h("span", { class: "chip missing" }, h("a", { href: `#/artist/name/${enc(x.name)}`, title: "Not in your library: see what they've made" }, x.name), pluginActions("related_artist.missing", { artist: x.name }, true));
}
// Whether a name has every word of a search, with or without its punctuation:
// "us girls", "u.s girls" and "u s girls" all find "U.S. Girls".
function nameMatcher(term) {
  const plain = (s) => s.normalize("NFD").replace(/[\p{M}'\u2018\u2019]/gu, "").toLowerCase();
  const apart = (s) => plain(s).split(/[^\p{L}\p{N}]+/u).filter(Boolean);
  const joined = (s) => plain(s).split(/\s+/).map((w) => w.replace(/[^\p{L}\p{N}]/gu, "")).filter(Boolean);
  const searches = [apart(term), joined(term)].filter((words) => words.length);
  return (name) => {
    const forms = [apart(name).join(" "), joined(name).join(" ")];
    return searches.some((words) => words.every((w) => forms.some((f) => f.includes(w))));
  };
}
async function searchView(term) {
  if ($("#search").value.trim() !== term) $("#search").value = term;
  const P = S.pid;
  const [ar, al, tr, bk, sr, best, { prog }] = await Promise.all([
    rpc(P, ["artists", 0, 30, `search:${term}`]), rpc(P, ["albums", 0, 24, `search:${term}`, "tags:lyjaSEk"]),
    rpc(P, ["titles", 0, 50, `search:${term}`, "tags:adles"]), rpc(P, ["albums", 0, 12, `search:${term}`, "tags:lyjaSd", "library_id:audiobooks"]),
    rpc(P, ["books", "series"]).catch(() => ({ series_loop: [] })),
    rpc(P, ["bestof", "suggest", `term:${term}`]).then((r) => r.suggest_loop || []).catch(() => []), bookPlaces(P)]);
  const matches = nameMatcher(term);
  const series = (sr.series_loop || []).filter((se) => matches(se.name));
  const sections = [
    ["artists", ar.count, "Artist", "Artists", () => h("div", { class: "names" }, ar.artists_loop.map((a) => collection(h("a", { href: `#/artist/${a.id}` }, a.artist), a.artist, [`artist_id:${a.id}`, `source:${a.artist}`])))],
    ["albums", al.count, "Album", "Albums", () => grid(al.albums_loop, albumTile, ["", ""])],
    ["songs", tr.count, "Song", "Songs", () => trackList(tr.titles_loop, t => play([`track_id:${t.id}`]), { meta: true, numbers: false })],
    ["series", series.length, "Book series", "Book series", () => grid(series, (se) => seriesTile(se, prog), ["", ""])],
    ["audiobooks", bk.count, "Audiobook", "Audiobooks", () => grid(bk.albums_loop.map((b) => ({ ...b, title: b.album, author: b.artist, duration_ms: (b.duration || 0) * 1000, position_ms: prog[b.id]?.position_ms })), (b) => bookTile(b), ["", ""])],
  ].filter(([, count]) => count > 0);
  const nav = h("nav", { class: "chips search-summary", "aria-label": "Search results" });
  // "Best of" and part of an artist, genre or decade offers mixes to play.
  // Any other search gets one only when it names an artist, genre or decade in full.
  const bestOf = /^(the )?best of\b/i.test(term);
  const mixes = best.length ? h("section", { class: "best-mixes" }, bestOf ? h("h2", {}, "Best of") : null,
    h("div", { class: "chips" }, best.map(({ name, params }) => h("button", { type: "button", class: "chip", "aria-label": `Play the best of ${name}`,
      onclick: playBest(`the best of ${name}`, params) }, svgIcon("play"), bestOf ? name : `Best of ${name}`)))) : null;
  const emptyLocal = sections.length || mixes ? null : h("div", {}, empty(`Nothing in your library matches "${term}"`, "Try fewer words, or part of a name."),
    pluginActions("search.empty", { query: term }));
  const container = h("div", {}, mixes, nav, emptyLocal);
  const addSection = ([key, count, singular, plural], results) => {
    nav.append(h("a", { class: "chip", href: `#/search/${enc(term)}/${key}`, onclick: (e) => {
      if (e.ctrlKey || e.metaKey || e.shiftKey || e.altKey) return;
      e.preventDefault();
      jumpToSearchSection(key);
    } }, `${Number(count).toLocaleString()} ${Number(count) === 1 ? singular : plural}`));
    container.append(h("section", {}, h("h2", { id: `search-${key}`, class: "search-section-title", tabindex: "-1" }, plural), results));
    if (decodeURIComponent(location.hash.split("/")[3] || "") === key && container.isConnected) jumpToSearchSection(key);
  };
  sections.forEach((section) => addSection(section, section[4]()));
  const providers = S.providers.filter((provider) => provider.navigation.recorded).map((provider) => ({
    key: provider.id, name: provider.navigation.label,
    query: () => rpc(P, [provider.id, "search", `term:${term}`]).then((r) => r.shows_loop || r.results || []),
    render: (items) => provider.navigation.rss ? grid(items, showTile, ["", ""]) : bbcProgrammeGrid(provider, items),
  }));
  // Artists a data provider knows that the library doesn't have.
  if (!bestOf) providers.unshift({
    key: "elsewhere", name: "Artists not in your library",
    query: () => rpc(P, ["searchartists", `term:${term}`]).then((r) => r.artists || []),
    render: (items) => grid(items, (x) => h("a", { class: "tile outside-artist", href: `#/artist/name/${enc(x.name)}` },
      h("span", { class: "art" }, x.image ? h("img", { src: x.image, alt: "", loading: "lazy", referrerpolicy: "no-referrer" }) : h("span", { class: "no-art" })),
      h("b", {}, x.name), x.fans ? h("small", {}, `${Number(x.fans).toLocaleString()} fans`) : null), ["", ""]),
  });
  providers.push({
    key: "live-stations", name: "Live stations",
    query: () => liveStations(P).then((stations) => stations
      .filter(({ station }) => matches(station.title))),
    render: (items) => h("div", { class: "stations" }, items.map(({ provider, station }) => stationCard(provider, station, null, P))),
  });
  const queryHash = location.hash.split("/").slice(0, 3).join("/");
  if (term.trim().length >= 2 && providers.length) {
    const status = h("p", { class: "muted", role: "status" }, "Searching media providers…");
    container.append(status);
    let remaining = providers.length;
    // Render the local page as soon as its own queries complete. Each provider
    // owns its request and can append results without waiting for the others.
    setTimeout(() => providers.forEach(async (provider) => {
      try {
        const items = await provider.query();
        if (location.hash.split("/").slice(0, 3).join("/") !== queryHash || S.pid !== P) return;
        if (items.length) {
          emptyLocal?.remove();
          addSection([provider.key, items.length, provider.name, provider.name], provider.render(items));
        }
      } catch (error) {
        if (location.hash.split("/").slice(0, 3).join("/") === queryHash && S.pid === P) {
          container.append(h("p", { class: "muted" }, `${provider.name}: ${error.message}`));
        }
      } finally {
        if (--remaining === 0) status.remove();
      }
    }), 0);
  }
  return container;
}

function jumpToSearchSection(key) {
  const heading = document.getElementById(`search-${key}`);
  heading?.focus({ preventScroll: true });
  heading?.scrollIntoView({ block: "start" });
}

// Change the presentation in place so switching layouts never changes
// the items on a shelf, or the order chosen by the listener.
function shelfLayout(label, preference, target, initial = "grid") {
  const layout = store.get(preference) || initial;
  target.dataset.layout = layout;
  return catalogueChoices(label, layout, [["grid", "Grid", "grid"], ["list", "Compact list", "albumList"]], (next) => {
    store.set(preference, next);
    target.dataset.layout = next;
  });
}

// ---------------------------------------------------------------- audiobooks
async function bookPlaces(player) {
  const places = await cataloguePages(player, "listening", "library_id:audiobooks").catch(() => []);
  return {
    prog: Object.fromEntries(places.map((b) => [b.album_id, b])),
    listening: { items: places.slice(0, RAIL_BATCH), count: places.length },
  };
}
async function booksView(authorId) {
  const P = S.pid;
  const [all, { prog, listening }, series] = await Promise.all([
    cataloguePages(P, "albums", "tags:lyjaSd", "library_id:audiobooks", ...(authorId ? [`artist_id:${authorId}`, "sort:yearalbum"] : [])),
    bookPlaces(P),
    rpc(P, ["books", "series"]).catch(() => ({ series_loop: [] })),
  ]);
  if (!authorId && !all.length) {
    const restricted = S.me?.role === "child" || pstate[P]?.profile;
    return h("div", {}, h("h1", {}, "Audiobooks"), restricted
      ? empty("No audiobooks available", "The current rules don’t allow any books.")
      : empty("No audiobooks yet", "Start the server with --audiobooks <folder> to add an audiobook library."));
  }
  const toBook = (a) => ({ ...a, title: a.album, author: a.artist, duration_ms: (a.duration || 0) * 1000, position_ms: prog[a.id]?.position_ms });
  // On the main shelf a series an author has more books outside of sits with
  // that author (Zog among Julia Donaldson's); their own page shows it.
  function groupSeries(albums, shelf = false) {
    const ids = new Set(albums.map((a) => a.id));
    const grouped = new Set();
    const seriesTiles = (series.series_loop || []).filter((se) => !(shelf && se.with_author)).flatMap((se) => {
      const books = se.books.filter((b) => ids.has(b.album_id));
      if (books.length < 2) return [];
      for (const b of books) grouped.add(b.album_id);
      return [{ series: { ...se, books, count: books.length }, name: se.name }];
    });
    return { seriesTiles, loose: albums.filter((a) => !grouped.has(a.id)) };
  }

  if (authorId) {
    // An author: photo and bio, their series, then their other books by year.
    const { seriesTiles, loose } = groupSeries(all);
    const name = all[0]?.artist || "";
    const about = h("div", { class: "author-about" });
    rpc(P, ["artistinfo", `artist_id:${authorId}`, "kind:author"]).then((info) => {
      if (!info.bio && !info.image) return;
      fill(about, info.image ? h("img", { src: info.image, alt: "" }) : null,
        h("div", {}, info.bio ? clampText(info.bio, info.bio_url ? h("a", { href: info.bio_url, target: "_blank", rel: "noopener" }, `Read more on ${info.bio_source}`) : null) : null));
    }).catch(() => {});
    if (!all.length) return empty("No books by this author", "None of their books can play on this player.");
    return h("div", { class: "book-shelf" }, h("p", { class: "crumb" }, h("a", { href: "#/books" }, "Audiobooks")), h("h1", {}, name), about,
      seriesTiles.length ? [h("h2", {}, "Series"), grid(seriesTiles, (t) => seriesTile(t.series, prog), ["", ""])] : null,
      loose.length ? [seriesTiles.length ? h("h2", {}, "Other books") : null, grid(loose.map(toBook), bookTile, ["", ""])] : null);
  }

  const sortName = (n) => (n || "").replace(/^(the|a|an)\s+/i, "").toLowerCase();
  function shelfTiles(albums) {
    const { seriesTiles, loose } = groupSeries(albums, true);
    const byAuthor = new Map();
    for (const a of loose) {
      const k = a.artist_id ? `author:${a.artist_id}` : `book:${a.id}`;
      if (!byAuthor.has(k)) byAuthor.set(k, []);
      byAuthor.get(k).push(a);
    }
    const tiles = [...seriesTiles];
    for (const bs of byAuthor.values()) {
      if (bs.length === 1) tiles.push({ book: toBook(bs[0]), name: bs[0].album });
      else tiles.push({ author: { id: bs[0].artist_id, name: bs[0].artist, books: bs.map(toBook) }, name: bs[0].artist });
    }
    return tiles.sort((x, y) => sortName(x.name).localeCompare(sortName(y.name)));
  }
  const tiles = shelfTiles(all);
  const shelf = grid(tiles, (t) => t.series ? seriesTile(t.series, prog) : t.author ? authorTile(t.author, prog) : bookTile(t.book), ["", ""]);
  // Jump straight to the first matching cover, leaving the shelf continuous.
  const targets = new Map();
  if (tiles.length >= 30) tiles.forEach((item, i) => {
    const first = sortName(item.name).normalize("NFD")[0]?.toUpperCase();
    const letter = /^[A-Z]$/.test(first || "") ? first : "#";
    if (!targets.has(letter)) targets.set(letter, $(".tile-link", shelf.children[i]));
  });
  return h("div", { class: "book-shelf" },
    h("div", { class: "head" }, h("h1", {}, "Audiobooks"),
      h("div", { class: "catalogue-tools" }, h("small", {}, catalogueCount(all.length, "book")),
        shelfLayout("Audiobook layout", "bookLayout", shelf))),
    listeningSection(P, "audiobooks", listening),
    targets.size > 1 ? catalogueJumps(targets, shelf) : shelf);
}
// An author's books outside any series: a mosaic of covers.
function authorTile(au, prog) {
  const cur = au.books.find((b) => prog[b.id]);
  const covers = au.books.slice(0, 4);
  return h("div", { class: "tile author-tile" },
    h("a", { class: "tile-link", href: `#/books/${au.id}` },
      h("span", { class: `art mosaic n${covers.length}` }, covers.map((b) => h("img", { loading: "lazy", alt: "", src: cover(b.artwork_track_id, 150), srcset: coverSrcset(b.artwork_track_id, 150), sizes: "auto, 130px" }))),
      h("b", {}, au.name), h("small", {}, cur ? (prog[cur.id].next_in_series ? `Up next · ${cur.title}` : `${cur.title} under way`) : `${au.books.length} books`)));
}
// When a listening session was: "This morning, 08:12", "Last night, 20:14",
// "Saturday evening", "3 Dec, afternoon".
function listenedWhen(secs) {
  const d = new Date(secs * 1000), now = new Date();
  const hr = d.getHours();
  const part = hr < 5 ? "night" : hr < 12 ? "morning" : hr < 17 ? "afternoon" : hr < 21 ? "evening" : "night";
  const clock = d.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
  const days = Math.round((new Date(now.toDateString()) - new Date(d.toDateString())) / 86400000);
  if (days === 0) return `${part === "night" ? "Tonight" : `This ${part}`}, ${clock}`;
  if (days === 1) return `${part === "night" ? "Last night" : `Yesterday ${part}`}, ${clock}`;
  if (days < 7) return `${d.toLocaleDateString([], { weekday: "long" })} ${part}, ${clock}`;
  return `${d.toLocaleDateString([], { day: "numeric", month: "short" })}, ${part}`;
}
async function bookView(id) {
  const P = S.pid;
  const b = await rpc(P, ["bookinfo", `album_id:${id}`]);
  const pos = b.position_ms || 0;
  const pct = b.duration_ms ? (100 * pos) / b.duration_ms : 0;
  const recapFrom = Math.max(0, pos - b.bedtime_recap_min * 60000);
  const bedtime = (from) => act(() => playBedtime(P, `album_id:${id}`, ...(from != null ? [`from_ms:${from}`] : [])))();
  const partAt = (ms) => { let n = 0; for (const p of b.parts) { if (ms >= p.start_ms) n++; } return b.parts[Math.max(0, n - 1)]?.title || ""; };
  // The synopsis: from the files, else looked up (Apple) after the page shows.
  const synopsisBox = h("div", { class: "synopsis" }, b.synopsis ? clampText(b.synopsis) : "");
  // The progress line follows playback: live while this book plays here,
  // and the saved place again once it stops.
  const fillBar = h("span", { style: `width:${pct}%` }), place = h("span", {});
  const who = S.me ? "You" : playerName(P);
  const saved = () => b.position_ms
    ? `${who} stopped at ${fmtMs(b.position_ms)}, ${partAt(b.position_ms)}${b.updated ? `, ${ago(b.updated)}` : ""}`
    : S.me || !P ? "Not started yet" : `Not started on ${playerName(P)}`;
  const show = (ms, text) => { fillBar.style.width = `${b.duration_ms ? (100 * ms) / b.duration_ms : 0}%`; place.textContent = text; };
  show(pos, saved());
  let wasHere = false;
  S.bookPage = () => {
    if (!place.isConnected || S.pid !== P) { S.bookPage = null; return; }
    const st = S.status, book = st?.audiobook;
    if (!waitingForPlayer && book && String(book.album_id) === String(id) && book.position_ms != null && st.mode !== "stop") {
      wasHere = true;
      const ms = Math.max(0, book.position_ms + (liveTime() - (st.time || 0)) * 1000);
      show(ms, `${st.mode === "play" ? "Playing" : "Paused"} at ${fmtMs(ms)}, ${partAt(ms)}`);
    } else if (wasHere) {
      wasHere = false;
      rpc(P, ["bookinfo", `album_id:${id}`]).then((x) => {
        if (S.bookPage && !wasHere) { b.position_ms = x.position_ms; b.updated = x.updated; show(x.position_ms || 0, saved()); }
      }).catch(() => {});
    }
  };
  if (!b.synopsis) rpc(P, ["bookextra", `album_id:${id}`]).then((x) => { if (x.synopsis) synopsisBox.replaceChildren(clampText(x.synopsis)); }).catch(() => {});
  // The cover is the big art, as on an album: title, author, progress and
  // the ways to play over it; the synopsis and earlier listening beside the
  // chapters where there's room.
  const hero = photoHero("cover-hero book-hero",
    h("p", { class: "crumb" }, h("a", { href: "#/books" }, "Audiobooks"),
      b.series ? [" · ", h("a", { href: `#/series/${enc(b.series.name)}` }, b.series.part ? `${b.series.name}, book ${b.series.part}` : b.series.name)] : null),
    h("h1", {}, b.title),
    h("p", { class: "hero-name" }, b.author_id ? h("a", { href: `#/books/${b.author_id}` }, b.author) : b.author, `, ${fmtMs(b.duration_ms)}`),
    b.narrators?.length ? h("p", { class: "read-by" }, `Read by ${b.narrators.length > 4 ? `${b.narrators.slice(0, 4).join(", ")} and ${b.narrators.length - 4} more` : b.narrators.join(", ")}`) : null,
    b.age_rating?.minimum_age != null || b.current_bedtime_book ? h("p", { class: "read-by" },
      b.age_rating?.minimum_age != null ? [bookAgeLabel({ ...b.age_rating, age_band: b.age_band }),
        b.age_band && b.age_band !== "18+" ? ` · Minimum age ${b.age_rating.minimum_age}` : ""] : null,
      b.current_bedtime_book ? [b.age_rating?.minimum_age != null ? " · " : "", "Current bedtime book"] : null) : null,
    h("div", { class: "meter-big" }, h("span", { class: "track" }, fillBar), place),
    // One way in (Continue / Play); the other ways to start live under ▾.
    h("div", { class: "bar-row hero-acts" },
      splitButton(pos ? "Continue" : "Play", () => play([`album_id:${id}`, "book:1"]), [
        mobile?.demo ? null : b.bedtime_extend ? { label: "Extend bedtime", note: `Carries on for ${b.bedtime_new_min} min, then switches off`, run: () => bedtime() }
          : { label: "Bedtime story", note: pos ? `Replays ${b.bedtime_recap_min} min, plays ${b.bedtime_new_min} more, then switches off` : `Plays ${b.bedtime_new_min} min, then switches off`, run: () => bedtime() },
        mobile?.demo || b.current_bedtime_book ? null : { label: "Make this my bedtime book", run: act(async () => {
          await rpc(P, ["bedtime", "select", `album_id:${id}`]);
          toast(`Set ${b.title} as your bedtime book`);
          route();
        }) },
        pos ? { label: "Start over", run: () => play([`album_id:${id}`, "book:1", "restart:1"], "load", "Playing from the beginning") } : null,
        pos ? { label: "Forget progress", run: act(() => forgetBook(id, b.title)) } : null,
        S.me && !mobile?.demo ? { label: "Bedtime minutes…", run: () => (location.hash = "#/settings/preferences/bedtime") } : null,
      ]),
      favouriteToggle("album", [`album_id:${id}`], b.title, { class: "btn quiet favourite-toggle", text: true }),
      mobile?.downloadButton("album", id, b.title),
      pluginActions("book", { author: b.author || b.artist || "", title: b.title || b.album || "", album_id: id, year: b.year || "" }),
      !S.admin ? null : h("button", { class: "btn quiet icon-only", title: "Edit details", "aria-label": "Edit details", onclick: () => editAlbum(id) }, svgIcon("edit"))));
  const showCover = () => { if (b.artwork_track_id != null) hero.setPhoto(cover(b.artwork_track_id, 900)); };
  showCover();
  // Admins change the cover from the header, as on an album.
  if (S.admin) hero.append(h("button", { type: "button", class: "btn quiet hero-cover-edit", onclick: act(async () => {
    const d = await api("GET", `/api/albums/${id}/details`);
    if (d.error) throw new Error(d.error);
    coverDialog(id, d.album, showCover);
  }) }, "Change cover"));
  return h("div", { class: "hero-wrap" }, hero, splitPage("book-page", [unsavedNote(id), synopsisBox,
    b.nights.length ? h("section", { class: "card" }, h("h2", {}, "Earlier listening"),
      h("p", { class: "muted" }, "Pick up from where an earlier session ended."),
      h("ol", { class: "list nights" }, b.nights.map((n) => h("li", {},
        h("span", { class: "main-col" }, h("b", {}, listenedWhen(n.started)),
          h("small", {}, `${fmtMs(n.start_ms)} to ${fmtMs(n.end_ms)}, ${partAt(n.start_ms)}${partAt(n.end_ms) !== partAt(n.start_ms) ? ` to ${partAt(n.end_ms)}` : ""}`)),
        h("span", { class: "bar-row" },
          h("button", { class: "mini", onclick: () => play([`album_id:${id}`, "book:1", `from_ms:${n.end_ms}`], "load", `Playing from ${fmtMs(n.end_ms)}`) }, "Play from here"),
          h("button", { class: "mini", title: `Bedtime story from ${fmtMs(n.end_ms)}`, onclick: () => bedtime(n.end_ms) }, "Bedtime")))))) : null,
  ].filter(Boolean), h("section", { class: "split-side book-chapters" }, h("h2", {}, "Chapters"),
    trackList(b.parts.map((p, i) => ({ id: p.track_id, title: p.title, duration: p.duration_ms / 1000, tracknum: String(i + 1) })), (t, i) => play([`album_id:${id}`, "book:1", `play_index:${i}`, "restart:1"]), { chapters: true }))));
}

// ---------------------------------------------------------------- media providers
const playUrl = (url, title) => act(async () => {
  const player = S.pid;
  if (!player) throw new Error("Choose a player first");
  const guard = await playbackGuard(player);
  if (!guard) return;
  await rpc(player, ["playlist", "play", url, title, ...guard]);
  toast(`Playing ${title}`);
  refreshStatus();
})();
async function radioView(providerId, arg, detail) {
  const providers = S.providers.filter(({ navigation }) => navigation.live || navigation.recorded);
  const radio = await rpc(S.pid, [INTERNET_RADIO.id, "stations"]).catch(() => ({}));
  // Internet Radio follows the live providers, before podcasts.
  const live = providers.filter(({ navigation }) => !navigation.rss);
  const tabs = [...live, ...(S.admin || radio.enabled ? [INTERNET_RADIO] : []), ...providers.filter((p) => !live.includes(p)), PODCASTS];
  const provider = tabs.find(({ id }) => id === providerId);
  const head = h("div", { class: "head radio-head" }, h("h1", {}, "Radio"),
    h("nav", { class: "seg radio-tabs", "aria-label": "Radio" },
      h("a", { href: "#/radio", "aria-current": !providerId ? "page" : null }, "Overview"),
      tabs.map((p) => h("a", { href: providerPath(p.id), "aria-current": p === provider ? "page" : null }, p.navigation.label))));
  if (!providerId) return h("div", {}, head, await radioOverview(providers, radio));
  if (provider === INTERNET_RADIO) return h("div", {}, head, await internetRadioView(radio));
  // A show's page is edge to edge under its big art, like an album's.
  if (provider === PODCASTS && arg) return podcastShowView(arg);
  if (provider === PODCASTS) return h("div", {}, head, await subscribedPodcastsView());
  if (!provider) return h("div", {}, head, empty(providerId ? "Provider unavailable" : "No radio providers",
    S.admin ? "Enable a provider in Settings → Plugins." : ""));
  const { id, navigation } = provider;
  let content;
  if (navigation.rss) {
    content = await podcastsView(arg, detail);
  } else if (arg?.startsWith("show:")) {
    // A programme's page is edge to edge under its picture.
    return sourceShowView(provider, arg.slice(5));
  } else if (arg?.startsWith("schedule:")) {
    content = await sourceScheduleView(provider, arg.slice(9));
  } else {
    const player = S.pid;
    const [live, browse, saved] = await Promise.all([
      navigation.live ? rpc(player, [id, "stations", "defaults:1"]).catch(() => null) : null,
      navigation.recorded ? rpc(player, [id, "browse"]).catch(() => null) : null,
      navigation.live ? savedFavourites(player) : null,
    ]);
    content = h("div", {},
      navigation.live && !live?.blocked ? liveProviderView(provider, live, saved, player) : null,
      (browse?.shelves || []).map((shelf) => h("section", {}, h("h2", {}, shelf.title), bbcProgrammeGrid(provider, shelf.shows))),
      !live?.stations_loop?.length && !browse?.shelves?.length && (browse?.blocked || live?.blocked)
        ? empty(browse?.blocked || live.blocked, "") : null);
  }
  return h("div", {}, head, content);
}
const stationName = (station) => station.title.toLowerCase().replace(/[^\p{L}\p{N}]/gu, "");
function combineStations(sections, radio) {
  const stations = sections.flatMap(({ provider, live }) =>
    (live?.stations_loop || []).map((station) => ({ provider, station })));
  const selected = new Set(stations.map(({ station }) => stationName(station)));
  for (const station of radio?.stations_loop || []) {
    if (!selected.has(stationName(station))) stations.push({ provider: INTERNET_RADIO, station });
  }
  return stations;
}
async function liveStations(player) {
  const load = (provider) => rpc(player, [provider.id, "stations"]).catch(() => null);
  const [radio, ...sections] = await Promise.all([load(INTERNET_RADIO),
    ...S.providers.filter(({ navigation }) => navigation.live).map(async (provider) => ({ provider, live: await load(provider) }))]);
  return combineStations(sections, radio);
}
async function radioOverview(providers, radio) {
  const player = S.pid;
  const load = (provider, action) => rpc(player, [provider.id, action]).catch(() => null);
  const [saved, ...sections] = await Promise.all([
    savedFavourites(player),
    ...[PODCASTS, ...providers.filter(({ navigation }) => !navigation.rss)].map(async (provider) => {
    const { navigation } = provider;
    const [live, progress, subscriptions] = await Promise.all([
      navigation.live ? load(provider, "stations") : null,
      navigation.recorded ? load(provider, "inprogress") : null,
      navigation.recorded ? load(provider, navigation.rss ? "shows" : "subscriptions") : null,
    ]);
    return { provider, live, progress, subscriptions };
  })]);
  const live = combineStations(sections, radio)
    .sort((a, b) => Number(saved?.has(b.station.url) || false) - Number(saved?.has(a.station.url) || false))
    .map(({ provider, station }) => stationCard(provider, station, saved, player));
  const progress = sections.flatMap(({ provider, progress }) =>
    (progress?.episodes || []).map((episode) => ({ provider, episode })))
    .sort((a, b) => (b.episode.updated || 0) - (a.episode.updated || 0));
  const subscriptions = sections.flatMap(({ provider, subscriptions }) => provider.navigation.rss
    ? (subscriptions?.shows || []).map(podcastSubscriptionTile)
    : (subscriptions?.shows_loop || []).map((show) => programmeTile(provider, show, {
      subtitle: show.network || provider.navigation.label, synopsis: show.synopsis,
    })));
  const choices = sections.filter(({ live }) => live?.can_choose);
  const choosers = choices.map(({ provider }) =>
    h("button", { type: "button", class: "btn quiet small", onclick: act(() => stationChooser(provider, true)) },
      choices.length > 1 ? `Choose ${provider.navigation.label} stations` : "Choose stations"));
  const stations = h("div", { class: "stations" }, live);
  return h("div", { class: "radio-overview" },
    h("section", {},
      h("div", { class: "head radio-section-head" }, h("h2", {}, "Live stations"), h("span", { class: "grow" }),
        live.length ? shelfLayout("Station layout", "stationLayout", stations, "list") : null, choosers),
      live.length ? stations : h("p", { class: "muted" }, "No live stations in your list.")),
    continuingEpisodes(progress.map(({ episode, provider }) => episodeRow(episode, { art: true, saved, provider }))),
    h("section", {}, h("h2", {}, "Subscribed programmes"),
      subscriptions.length ? h("div", { class: "grid" }, subscriptions)
        : h("p", { class: "muted" }, "Find programmes to subscribe to in the provider tabs.")));
}

// ---------------------------------------------------------------- internet radio
// The household's stations, then the Radio Browser directory to find more.
// Anyone allowed live radio can browse and play; admins add and remove.
const radioEdit = async (change) => {
  const result = await api("PUT", "/api/internet-radio", change);
  if (result.error) throw new Error(result.error);
};
const displayNames = (type) => { try { return new Intl.DisplayNames(navigator.languages, { type, fallback: "none" }); } catch { return null; } };
const regionNames = displayNames("region"), languageNames = displayNames("language");
const named = (names, code, fallback = "") => { try { return (code && names?.of(code)) || fallback; } catch { return fallback; } };
const radioCountry = (st) => named(regionNames, st.country_code, st.country);
const radioQuality = (st) => [st.codec, st.bitrate ? `${st.bitrate}k` : null].filter(Boolean).join(" ");
const radioGenres = (st) => (st.tags || []).slice(0, 3).join(", ");
// A station's logo on a soft tile, or its initials where it has none or
// it won't load (many directory logos are dead links or web pages).
function radioLogo(st) {
  const hue = [...st.title].reduce((n, c) => (n * 31 + c.codePointAt(0)) % 360, 7);
  const initials = () => h("span", { class: "radio-mono", style: `--hue:${hue}` },
    st.title.replace(/[^\p{L}\p{N}\s]/gu, " ").split(/\s+/).filter(Boolean).slice(0, 2).map((w) => [...w][0]).join("").toUpperCase() || "♪");
  const art = h("span", { class: "radio-art", "aria-hidden": "true" });
  art.append(st.logo ? h("img", { src: st.logo, alt: "", loading: "lazy", referrerpolicy: "no-referrer",
    onload: (e) => {
      const img = e.currentTarget;
      if (img.naturalWidth < 16 || img.naturalHeight < 16) { img.replaceWith(initials()); return; }
      const r = img.naturalWidth / img.naturalHeight;
      if (r > 1.25 || r < 0.8) img.classList.add("fit");
    },
    onerror: (e) => e.currentTarget.replaceWith(initials()) }) : initials());
  return art;
}
// Filters for finding stations, kept while you move around the app.
const radioSearch = { name: "", genre: "", country: "", language: "", quality: "", order: "popular" };
const RADIO_QUALITY = [["", "Any quality"], ["128", "128 kbps or better"], ["256", "256 kbps or better"],
  ["AAC", "AAC"], ["MP3", "MP3"], ["FLAC", "Lossless (FLAC)"]];
const RADIO_ORDER = [["popular", "Most popular"], ["trending", "Trending"], ["listened", "Most listened"],
  ["bitrate", "Best quality"], ["name", "Name"]];

async function internetRadioView(radio) {
  const P = S.pid;
  if (!radio.enabled) {
    if (!S.admin) return empty("Internet radio is off", "");
    return h("div", { class: "empty" }, h("strong", {}, "Internet radio is off"),
      h("p", {}, "Turn it on to browse tens of thousands of stations from the Radio Browser directory, and pick some for the household."),
      h("button", { class: "btn", type: "button", onclick: act(async () => { await radioEdit({ action: "enable", enabled: true }); route(); }) },
        "Turn on internet radio"));
  }
  if (radio.blocked) return empty("Internet radio is blocked on this player", "Parental controls here don’t allow internet streams.");
  const saved = await savedFavourites(P);
  let household = radio.stations_loop || [];
  const cards = h("div", { class: "stations" });
  const none = h("p", { class: "muted" });
  const paint = () => {
    cards.replaceChildren(...household.map((st) => stationCard(INTERNET_RADIO, st, saved, P, { onRemove: refresh })));
    cards.hidden = !household.length;
    none.hidden = !!household.length;
    none.textContent = S.admin ? "No stations yet. Add some from the directory below: they appear here and on the Radio overview for everyone."
      : "No stations have been picked for the household yet. Find one below.";
    finder.added(household);
  };
  async function refresh() {
    household = (await rpc(P, [INTERNET_RADIO.id, "stations"])).stations_loop || [];
    paint();
  }
  const addStream = () => customRadioStream(async (title, stream) => {
    await radioEdit({ action: "adopt", title, stream });
    toast(`Added ${title}`);
    await refresh();
  });
  const finder = radioFinder(P, refresh);
  paint();
  return h("div", { class: "radio-overview internet-radio" },
    h("section", {},
      h("div", { class: "head radio-section-head" }, h("h2", {}, "Household stations"), h("span", { class: "grow" }),
        S.admin ? rowOptions("Internet Radio", "Internet radio options", (close) => [
          h("button", { type: "button", onclick: () => { close(); addStream(); } }, "Add a stream URL"),
          h("button", { type: "button", onclick: act(async () => {
            close();
            await radioEdit({ action: "enable", enabled: false });
            toast("Internet radio turned off");
            route();
          }) }, "Turn off internet radio")]) : null),
      cards, none),
    finder.element);
}

// Search, genre chips and filters over the directory, a page at a time.
function radioFinder(P, onAdded) {
  const f = radioSearch;
  let added = new Map();
  let offset = 0, version = 0;
  const shown = new Set();
  const grid = h("div", { class: "grid radio-results" });
  const status = h("p", { class: "muted", role: "status" }, "Finding stations…");
  const moreButton = h("button", { class: "btn quiet", type: "button", onclick: act(() => load(true)) }, "Show more stations");
  const more = h("div", { class: "radio-more", hidden: true }, moreButton);
  const reset = h("button", { class: "btn quiet radio-reset", type: "button", hidden: true, onclick: () => {
    Object.assign(f, { name: "", genre: "", country: "", language: "", quality: "", order: "popular" });
    search.value = "";
    for (const el of [country, language, quality, order]) el.value = f[el.name];
    paintGenres();
    load();
  } }, "Clear filters");
  const choose = (name, label, options) => h("select", { class: "inp", name, "aria-label": label,
    onchange: (e) => { f[name] = e.currentTarget.value; load(); } },
  options.map(([value, text]) => h("option", { value, selected: value === f[name] ? true : null }, text)));
  let typing;
  const search = h("input", { type: "search", class: "inp", name: "name", value: f.name, placeholder: "Search stations",
    "aria-label": "Search stations by name", oninput: () => {
      clearTimeout(typing);
      typing = setTimeout(() => { if (search.isConnected) { f.name = search.value.trim(); load(); } }, 300);
    } });
  const country = choose("country", "Country", [["", "Any country"]]);
  const language = choose("language", "Language", [["", "Any language"]]);
  const quality = choose("quality", "Quality", RADIO_QUALITY);
  const order = choose("order", "Sort by", RADIO_ORDER);
  const genres = h("div", { class: "chips radio-genres", role: "group", "aria-label": "Genres" });
  let genreList = [], allGenres = false;
  function paintGenres() {
    const names = genreList.map((g) => g.name);
    if (f.genre && !names.includes(f.genre)) names.unshift(f.genre);
    const shown = allGenres ? names : names.slice(0, 18);
    if (f.genre && !shown.includes(f.genre)) shown.push(f.genre);
    const chip = (name, label = name) => h("button", { type: "button", class: "chip", "aria-pressed": String(f.genre === name),
      onclick: () => { f.genre = name; paintGenres(); load(); } }, label);
    genres.replaceChildren(chip("", "All genres"), ...shown.map((name) => chip(name)),
      names.length > 18 ? h("button", { type: "button", class: "chip quiet", onclick: () => { allGenres = !allGenres; paintGenres(); } },
        allGenres ? "Fewer genres" : "More genres") : null);
  }
  paintGenres();
  rpc(P, [INTERNET_RADIO.id, "filters"]).then((r) => {
    genreList = r.genres || [];
    paintGenres();
    const options = (rows, label) => rows.map((row) => [row.value, label(row)]).filter(([, text]) => text)
      .sort((a, b) => a[1].localeCompare(b[1]));
    country.append(...options((r.countries || []).map((c) => ({ ...c, value: c.code })), (c) => named(regionNames, c.code, c.name))
      .map(([value, text]) => h("option", { value }, text)));
    language.append(...options((r.languages || []).map((l) => ({ ...l, value: l.name })),
      (l) => named(languageNames, l.code, l.name.replace(/^./, (c) => c.toUpperCase())))
      .map(([value, text]) => h("option", { value }, text)));
    country.value = f.country;
    language.value = f.language;
  }).catch(() => {});

  const query = () => {
    const tags = { name: f.name, genre: f.genre, country: f.country, language: f.language, order: f.order,
      ...(/^\d+$/.test(f.quality) ? { min_bitrate: f.quality } : { codec: f.quality }) };
    return [...Object.entries(tags).filter(([, v]) => v).map(([k, v]) => `${k}:${v}`), `offset:${offset}`];
  };
  async function load(append = false) {
    const current = ++version;
    if (!append) {
      offset = 0;
      status.hidden = false;
      status.textContent = "Finding stations…";
      grid.setAttribute("aria-busy", "true");
    }
    reset.hidden = !(f.name || f.genre || f.country || f.language || f.quality || f.order !== "popular");
    moreButton.disabled = true;
    try {
      const r = await rpc(P, [INTERNET_RADIO.id, "directory", ...query()]);
      if (current !== version) return;
      if (!append) shown.clear();
      // The directory often lists a station once per stream, sometimes without its country.
      const key = (st) => st.title.toLowerCase().replace(/[^\p{L}\p{N}]/gu, "");
      const tiles = (r.stations || []).filter((st) => !shown.has(key(st)) && shown.add(key(st))).map(tile);
      if (append) grid.append(...tiles); else grid.replaceChildren(...tiles);
      offset = r.next ?? offset + tiles.length;
      more.hidden = !r.more;
      status.hidden = !!grid.children.length;
      if (!grid.children.length) status.textContent = "No stations match. Try another genre or fewer filters.";
    } catch (error) {
      if (current !== version) return;
      if (!append) grid.replaceChildren();
      status.hidden = false;
      status.textContent = error.message;
    } finally {
      if (current === version) {
        grid.removeAttribute("aria-busy");
        moreButton.disabled = false;
      }
    }
  }
  function tile(st) {
    const mine = () => added.get(st.id);
    const play = (e) => { e.preventDefault(); playUrl(mine()?.url || st.stream, st.title); };
    const adopt = () => mine() ? h("span", { class: "ta done", title: "In household stations" }, svgIcon("check"))
      : h("button", { class: "ta", type: "button", title: "Add to household stations", "aria-label": `Add ${st.title} to household stations`,
        onclick: act(async (e) => {
          e.stopPropagation();
          const { id: directory_id, stream, title, country, logo, country_code, tags, codec, bitrate, homepage } = st;
          await radioEdit({ action: "adopt", title, stream, country, directory_id, logo, country_code, tags, codec, bitrate, homepage });
          toast(`Added ${title}`);
          await onAdded();
        }) }, svgIcon("add"));
    const el = h("div", { class: "tile radio-tile", "data-id": st.id },
      h("button", { class: "tile-link", type: "button", title: `Play ${st.title}`, onclick: play },
        h("span", { class: "art" }, radioLogo(st)),
        h("b", {}, st.title),
        h("small", {}, [radioQuality(st), radioCountry(st)].filter(Boolean).join(" · ") || "Internet radio"),
        st.tags?.length ? h("small", { class: "radio-tags" }, radioGenres(st)) : null),
      h("div", { class: "tile-acts" },
        h("button", { class: "ta main", type: "button", title: "Play", "aria-label": `Play ${st.title}`, onclick: play }, svgIcon("play")),
        S.admin ? adopt() : null));
    el.refresh = () => { if (S.admin) el.querySelector(".tile-acts").lastChild.replaceWith(adopt()); };
    return el;
  }
  load();
  return {
    element: h("section", {},
      h("div", { class: "head radio-section-head" }, h("h2", {}, "Find stations"), h("span", { class: "grow" }),
        h("small", { class: "muted" }, "From ", h("a", { href: "https://www.radio-browser.info/", target: "_blank", rel: "noopener" }, "Radio Browser"))),
      h("form", { class: "radio-filters", role: "search", "aria-label": "Find stations", onsubmit: (e) => {
        e.preventDefault();
        clearTimeout(typing);
        f.name = search.value.trim();
        load();
      } }, search, country, language, quality, order, reset),
      genres, status, grid, more),
    added(stations) {
      added = new Map(stations.filter((st) => st.directory_id).map((st) => [st.directory_id, st]));
      for (const el of grid.children) el.refresh?.();
    },
  };
}

function customRadioStream(save) {
  const dialog = h("dialog", { class: "dlg radio-stream-dialog", "aria-labelledby": "radio-custom-title" },
    h("div", { class: "dlg-head" }, h("h2", { id: "radio-custom-title" }, "Add a custom stream")));
  const error = h("p", { class: "radio-stream-error", role: "alert", hidden: true });
  const submit = h("button", { class: "btn", type: "submit" }, "Add station");
  const form = h("form", { oninput: () => { error.hidden = true; }, onsubmit: async (event) => {
    event.preventDefault();
    const title = form.elements.title.value.trim();
    const stream = form.elements.stream.value.trim();
    error.hidden = true;
    if (event.submitter?.value === "play") {
      if (!/^https?:\/\//i.test(stream)) {
        error.textContent = "Enter an HTTP or HTTPS stream URL.";
        error.hidden = false;
        return;
      }
      playUrl(stream, title || new URL(stream).hostname);
      return;
    }
    submit.disabled = true;
    try {
      await save(title, stream);
      dialog.close();
    } catch (err) {
      error.textContent = err.message;
      error.hidden = false;
    } finally {
      submit.disabled = false;
    }
  } }, h("div", { class: "dlg-body radio-stream-fields" },
    h("label", {}, "Station name", h("input", { name: "title", class: "inp", required: true, maxlength: 160, autofocus: true })),
    h("label", {}, "Stream URL", h("input", { name: "stream", class: "inp", type: "url", required: true,
      placeholder: "https://…", "aria-describedby": "radio-stream-formats" })),
    h("small", { id: "radio-stream-formats", class: "muted" }, "MP3, AAC or HLS streams, or an M3U or PLS playlist.")),
  h("div", { class: "dlg-foot" }, error,
    h("button", { class: "btn quiet", type: "button", onclick: () => dialog.close() }, "Cancel"),
    h("button", { class: "btn quiet", type: "submit", value: "play", formnovalidate: true, onclick: (event) => {
      if (!form.elements.stream.reportValidity()) event.preventDefault();
    } }, "Play"), submit));
  dialog.append(form);
  dialog.addEventListener("close", () => dialog.remove(), { once: true });
  showDialog(dialog);
}

const stationSchedulePath = (id, st) => `${providerPath(id)}/schedule:${enc(st.service || st.id)}`;
function stationCatchup(id, station) {
  return h("a", { class: "ico station-catchup", href: stationSchedulePath(id, station),
    title: "Catch-up", "aria-label": `Catch-up for ${station.title}` }, svgIcon("calendar"));
}
// A live station with its artwork, what's on and the programme description.
function stationCard(provider, st, saved, P, { onRemove } = {}) {
  const { id, navigation } = provider;
  const track = h("span", { class: "st-track", hidden: true });
  if (provider !== INTERNET_RADIO) rpc(P, [id, "track", `id:${st.id}`]).then((r) => {
    if (r.track) { track.textContent = `Now playing: ${r.track.artist}, ${r.track.title}`; track.hidden = false; }
  }).catch(() => {});
  const url = st.url;
  // Internet stations have no programmes: the name leads, with genre, country and quality.
  const internet = provider === INTERNET_RADIO;
  const play = h("button", { class: "station", onclick: () => playUrl(url, st.title), "aria-label": `Play ${st.title}` },
    internet ? h("span", { class: "st-art" }, radioLogo(st)) : h("span", { class: "st-art" },
      h("img", { src: st.image || st.logo || "/imageproxy/none", alt: "", loading: "lazy" }),
      st.logo ? h("img", { class: "st-logo", src: st.logo, alt: "", loading: "lazy" }) : null),
    internet ? h("span", { class: "st-text" },
      h("span", { class: "st-name" }, radioCountry(st) || navigation.label),
      h("b", { class: "st-prog" }, st.title),
      h("small", {}, [radioQuality(st), radioGenres(st)].filter(Boolean).join(" · ")))
      : h("span", { class: "st-text" },
        h("span", { class: "st-name" }, st.title),
        st.on_now ? h("b", { class: "st-prog" }, st.on_now) : null,
        h("small", {}, [st.slot, st.left].filter(Boolean).join(", ")),
        st.synopsis ? h("span", { class: "st-syn" }, st.synopsis) : null,
        track));
  return h("div", { class: "station-card" }, play, h("div", { class: "station-actions" },
    favouriteToggle("station", [`id:${st.id}`, `title:${st.title}`, `provider:${id}`], st.title,
      { class: "ico favourite-toggle station-favourite", saved: saved?.has(url) ?? null }),
    navigation.recorded ? stationCatchup(id, st) : null,
    internet && S.admin && onRemove ? rowOptions(st.title, "Station options", (close) => [
      st.homepage ? h("a", { href: st.homepage, target: "_blank", rel: "noopener", onclick: close }, "Station website") : null,
      h("button", { type: "button", onclick: act(async () => {
        close();
        await radioEdit({ action: "remove", id: st.id });
        toast(`Removed ${st.title}`);
        await onRemove();
      }) }, "Remove from household stations"),
    ]) : null));
}
function liveProviderView(provider, catalogue, saved, P) {
  const { navigation } = provider;
  const live = catalogue?.stations_loop || [];
  const national = live.filter((s) => !s.local), localSt = live.filter((s) => s.local);
  const stationRow = (st) => stationCard(provider, st, saved, P);
  return h("section", {},
    h("h2", {}, "Live stations"),
    national.length ? h("div", { class: "stations" }, national.map(stationRow)) : null,
    localSt.length ? h("div", {}, h("h3", {}, navigation.local_label || "Local stations"), h("div", { class: "stations" }, localSt.map(stationRow))) : null,
    live.length ? null : h("p", { class: "muted" }, catalogue ? "No stations selected by the server." : "Live stations are unavailable."));
}
function programmeArt(image, size = 320) {
  return image ? `/imageproxy/${enc(image)}/image_${size}x${size}_m.jpg` : "/imageproxy/none";
}
function programmeTile(provider, show, { subtitle = show.network, synopsis } = {}) {
  return h("a", { class: "tile", href: `${providerPath(provider.id)}/show:${enc(show.id)}` },
    h("img", { src: programmeArt(show.image), alt: "", loading: "lazy" }),
    h("b", {}, show.explicit ? [explicitMark(), " "] : null, show.title),
    subtitle ? h("small", {}, subtitle) : null,
    synopsis ? h("small", { class: "programme-synopsis" }, synopsis) : null);
}
function bbcProgrammeGrid(provider, programmes) {
  return h("div", { class: "grid" }, programmes.map((show) => programmeTile(provider, show)));
}
// `onShow`: rows on the show's own page, which don't repeat its name.
function bbcEpisodeRows(provider, episodes, onShow = false) {
  return episodes.map((episode) => episodeRow(episode, { art: true, provider, onShow }));
}
async function sourceShowView(provider, pid) {
  const player = S.pid;
  const rules = (command, offset = 0) => rpc(player, [provider.id, command, offset, `pid:${pid}`]);
  const [initial, info] = await Promise.all([
    rules("archive").catch(() => ({})),
    rules("programme_info").then(({ programme }) => programme).catch(() => null),
  ]);
  if (initial.blocked) return empty(initial.blocked, "");
  const r = initial.count ? initial : await rules("episodes").catch(() => initial);
  const title = info?.title || r.title || provider.navigation.label;
  const rows = h("ol", { class: "list eps" }, bbcEpisodeRows(provider, r.episodes_loop || [], true));
  let offset = 30;
  const moreLabel = h("span", {}, "Load more episodes");
  const more = h("button", { class: "episode-more", type: "button", hidden: !r.more, onclick: act(async () => {
    more.disabled = true;
    moreLabel.textContent = "Loading episodes…";
    try {
      const page = await rules("archive", offset);
      rows.append(...bbcEpisodeRows(provider, page.episodes_loop || [], true));
      offset += 30;
      more.hidden = !page.more;
    } finally {
      more.disabled = false;
      moreLabel.textContent = "Load more episodes";
    }
  }) }, moreLabel, svgIcon("chevron"));
  let subscribed = !!initial.subscribed;
  const toggle = h("button", { class: "btn quiet", "aria-pressed": String(subscribed), onclick: act(async () => {
    await rpc(player, [provider.id, subscribed ? "unsubscribe" : "subscribe", `pid:${pid}`, `title:${title}`]);
    subscribed = !subscribed;
    toggle.textContent = subscribed ? "Subscribed" : "Subscribe";
    toggle.setAttribute("aria-pressed", String(subscribed));
  }) }, subscribed ? "Subscribed" : "Subscribe");
  // The programme's picture is the big art, at its own shape, as on an
  // artist page: title, network and Subscribe over it, episodes underneath.
  // "Sounds" is the BBC's network for Sounds-only shows: nothing new to say.
  const network = info?.network && !/^(bbc )?sounds$/i.test(info.network) && info.network !== provider.navigation.label ? info.network : null;
  const hero = photoHero("programme-hero",
    h("p", { class: "crumb" }, h("a", { href: "#/radio" }, "Radio"), " · ", h("a", { href: providerPath(provider.id) }, provider.navigation.label)),
    h("h1", {}, title),
    network ? h("p", { class: "hero-name" }, network) : null,
    player || S.me ? h("div", { class: "bar-row hero-acts" }, toggle) : null);
  const image = info?.image || r.episodes_loop?.[0]?.image;
  if (image) hero.setPhoto(programmeArt(image, 1280));
  return h("div", { class: "hero-wrap" }, hero, h("div", { class: "hero-body" },
    info?.description || info?.synopsis ? showDescription(info.description || info.synopsis) : null,
    r.count || r.more ? h("div", { class: "programme-episodes" }, rows, more) : empty("No episodes available", "")));
}
async function sourceScheduleView(provider, station) {
  const dates = Array.from({ length: 30 }, (_, i) => {
    const day = new Date();
    day.setDate(day.getDate() - i);
    const date = day.toLocaleDateString("sv-SE", { timeZone: "Europe/London" });
    return h("option", { value: date }, day.toLocaleDateString(undefined, { dateStyle: "medium" }));
  });
  const results = h("div", { role: "status" }, "Loading schedule…");
  const select = h("select", { class: "inp", "aria-label": "Broadcast date", onchange: act(load) }, dates);
  let version = 0;
  async function load() {
    const current = ++version;
    const r = await rpc(S.pid, [provider.id, "schedule", `id:${station}`, `date:${select.value}`]);
    if (current !== version) return;
    results.replaceChildren(r.count ? h("ol", { class: "list eps" }, bbcEpisodeRows(provider, r.episodes_loop))
      : empty(r.blocked || "Nothing available to catch up on for this date", ""));
  }
  void act(load)();
  return h("div", {}, h("div", { class: "head" }, h("h1", {}, "Catch-up"), select,
    h("a", { href: providerPath(provider.id) }, `Back to ${provider.navigation.label}`)), results);
}
// A dialog listing every station: tick the ones to show, search as you type.
async function stationChooser(provider, personal = false) {
  const P = S.pid;
  const r = await rpc(personal ? P : "", [provider.id, "stations", "all:1", ...(personal ? [] : ["defaults:1"])]);
  if (r.blocked) throw new Error(r.blocked);
  const all = r.stations_loop || [];
  const shown = new Set(all.filter((s) => s.selected).map((s) => s.id));
  // "All"/"None" act on the stations currently shown by the search.
  const setAll = (sec, on) => sec.querySelectorAll("label.pick:not([hidden])").forEach((l) => { l.querySelector("input").checked = on; on ? shown.add(l.dataset.id) : shown.delete(l.dataset.id); });
  const row = (s) => h("label", { class: "pick", "data-name": s.title.toLowerCase(), "data-id": s.id },
    h("input", { type: "checkbox", checked: shown.has(s.id) ? true : null, onchange: (e) => (e.target.checked ? shown.add(s.id) : shown.delete(s.id)) }),
    s.logo ? h("img", { src: s.logo, alt: "", loading: "lazy" }) : h("span", { class: "pick-ph" }), h("span", {}, s.title));
  const group = (title, list) => h("section", { class: "pick-group" },
    h("div", { class: "pick-head" }, h("h3", {}, title),
      h("button", { type: "button", class: "mini", onclick: (e) => setAll(e.target.closest("section"), true) }, "All"),
      h("button", { type: "button", class: "mini", onclick: (e) => setAll(e.target.closest("section"), false) }, "None")),
    h("div", { class: "pick-list" }, list.map(row)));
  const nat = all.filter((s) => !s.local), loc = all.filter((s) => s.local);
  const body = h("div", { class: "dlg-body" }, group("National stations", nat), group("Local stations", loc));
  const filter = h("input", { type: "search", class: "inp", placeholder: "Find a station", "aria-label": "Find a station", oninput: () => {
    const q = filter.value.trim().toLowerCase();
    body.querySelectorAll("label.pick").forEach((l) => (l.hidden = q && !l.dataset.name.includes(q)));
    body.querySelectorAll("section").forEach((sec) => (sec.hidden = !sec.querySelector("label.pick:not([hidden])")));
  } });
  const dlg = h("dialog", { class: "dlg dlg-wide", "aria-label": `Choose ${provider.navigation.label} stations` },
    h("div", { class: "dlg-head" }, h("h2", {}, "Choose stations"), h("p", { class: "muted" }, personal ? "Choose which stations appear on your Radio overview." : "Choose which stations appear on this provider’s tab and in listeners’ default lists."), filter),
    body,
    h("div", { class: "dlg-foot" },
      personal && r.personal ? h("button", { class: "btn quiet", onclick: act(async () => {
        await rpc(P, [provider.id, "station_preferences", "defaults:1"]);
        dlg.close(); toast("Using provider defaults"); route();
      }) }, "Use defaults") : null,
      h("button", { class: "btn quiet", onclick: () => dlg.close() }, "Cancel"),
      h("button", { class: "btn", onclick: act(async () => {
        if (personal) {
          await rpc(P, [provider.id, "station_preferences", `ids:${[...shown].join(",")}`]);
        } else {
          const hidden = all.filter((s) => !shown.has(s.id)).map((s) => s.id);
          await pluginChange(provider, { action: "settings", hidden });
        }
        dlg.close(); toast("Stations saved"); route();
      }) }, "Save")));
  dlg.addEventListener("close", () => dlg.remove());
  showDialog(dlg);
  filter.focus();
}

// ---------------------------------------------------------------- podcasts
// Subscriptions and listening progress belong to the person listening (the
// signed-in browser's person), like audiobook places; the player only plays.
const epPlay = (e, mode = "play", restart) => act(async () => {
  if (!S.pid) throw new Error("Choose a player first");
  const player = S.pid, guard = mode === "play" ? await playbackGuard(player) : [];
  if (!guard) return;
  const r = await rpc(player, [PODCASTS.id, "play", ...guard, `id:${e.id}`, `mode:${mode}`, ...(restart ? ["restart:1"] : [])]);
  toast(mode === "add" ? "Added to the queue" : mode === "insert" ? "Playing next" : r.resumed_ms ? `Resuming from ${fmtMs(r.resumed_ms)}` : `Playing ${e.title}`);
  refreshStatus();
})();
function continuingEpisodes(rows) {
  if (!rows.length) return null;
  for (const row of rows) row.single = true; // unrelated shows: nothing plays on into the next
  const section = h("section", {}, h("h2", {}, "Continue listening"), h("ol", { class: "list eps" }, rows));
  S.refreshListening = () => {
    const url = playingItem()?.url;
    for (const row of rows) row.hidden = row.episode[0] === url;
    section.hidden = rows.every((row) => row.hidden);
  };
  S.refreshListening();
  return section;
}

function episodeRow(e, opts = {}) {
  const remote = !!e.url;
  const provider = opts.provider?.id || PODCASTS.id;
  const started = e.position_ms && !e.finished;
  const pct = started && e.duration_ms ? Math.min(100, (100 * e.position_ms) / e.duration_ms) : 0;
  const when = typeof e.published === "number" && e.published ? new Date(e.published * 1000).toLocaleDateString([], { day: "numeric", month: "short", year: "numeric" })
    : typeof e.published === "string" ? e.published.replace(/ \d\d:\d\d:\d\d.*$/, "") : null;
  const time = started && e.duration_ms ? `${fmtMs(Math.max(0, e.duration_ms - e.position_ms))} left`
    : started ? fmtMs(e.position_ms) : e.duration_ms ? fmtMs(e.duration_ms) : null;
  const details = [time, e.finished ? "Played" : null, opts.art && !opts.onShow ? e.show || opts.provider?.navigation.label : null, when, e.description]
    .filter(Boolean).join(" · ");
  const playEpisode = (mode) => {
    if (!remote) return epPlay(e, mode);
    if (mode === "play") return playUrl(e.url, e.title);
    return act(async () => {
      if (!S.pid) throw new Error("Choose a player first");
      await rpc(S.pid, ["playlist", mode, e.url, e.title]);
      toast(mode === "insert" ? "Playing next" : "Added to the queue");
    })();
  };
  const fromHere = () => {
    // Include pages appended with "Load more" in the displayed order.
    const episodes = [];
    for (let el = row; el?.episode; el = el.nextElementSibling) {
      if (!el.hidden) episodes.push(el.episode);
    }
    if (row.single || episodes.length === 1) return playEpisode("play");
    return act(async () => {
      const player = S.pid;
      if (!player) throw new Error("Choose a player first");
      const guard = await playbackGuard(player);
      if (!guard) return;
      const r = await rpc(player, ["playlist", "play", `episodes:${JSON.stringify(episodes)}`, ...guard]);
      toast(r.resumed_ms ? `Resuming from ${fmtMs(r.resumed_ms)}` : `Playing ${e.title}`);
      refreshStatus();
    })();
  };
  const favourite = remote ? ["radio_episode", [`url:${e.url}`], e.url] : ["episode", [`id:${e.id}`], `podcast:ep:${e.id}`];
  const markPlayed = !!(e.finished || started);
  const favouriteItem = favouriteOption(favourite[0], favourite[1], e.title, opts.saved?.has(favourite[2]) ?? null);
  // As for a song: a click plays from here, and the rest is in the menu.
  const menu = (close) => [
    menuHeading(e.title, opts.onShow ? null : e.show),
    menuChoice("Play", close, fromHere),
    !row.single && menuChoice("Play Only This", close, () => playEpisode("play")),
    menuChoice("Play Next", close, () => playEpisode("insert")),
    menuChoice("Add to Queue", close, () => playEpisode("add")),
    favouriteItem(close),
    menuChoice(markPlayed ? "Mark as not played" : "Mark as played", close, act(async () => {
      await rpc(S.pid, [provider, "played", remote ? `url:${e.url}` : `id:${e.id}`, `played:${markPlayed ? 0 : 1}`]);
      route();
    })),
  ];
  const more = rowOptions(e.title, "Episode options", menu);
  const row = h("li", { class: `ep${e.finished ? " played" : ""}` },
    opts.art ? h("img", { src: remote || /^https?:/.test(e.image || "") ? programmeArt(e.image, 120) : e.image || "/imageproxy/none", alt: "", loading: "lazy" }) : null,
    h("button", { class: "main-col", title: e.guidance || details, onclick: fromHere },
      h("b", {}, e.explicit && !opts.showExplicit ? [explicitMark(), " "] : null, e.title),
      details ? h("small", {}, details) : null,
      started && e.duration_ms ? h("span", { class: "ep-meter" }, h("span", { style: `width:${pct}%` })) : null),
    more);
  row.episode = [e.url || `podcast:ep:${e.id}`, e.title];
  return itemGestures(row, more, menu);
}
// A show from the charts or a search: open it to look, or subscribe straight away.
function showTile(f) {
  const appleId = f.apple_id ? [`apple_id:${f.apple_id}`] : [];
  const open = act(async () => { const r = await rpc(S.pid, [APPLE_PODCASTS, "open", `url:${f.feed_url}`, `explicit:${f.explicit ? 1 : 0}`, ...appleId]); location.hash = podcastPath(r.key || r.id); });
  const sub = (e) => { e.preventDefault(); e.stopPropagation(); act(async () => {
    if (!S.pid && !S.me) throw new Error("Sign in or choose a player first");
    await rpc(S.pid, [APPLE_PODCASTS, "subscribe", `url:${f.feed_url}`, `explicit:${f.explicit ? 1 : 0}`, ...appleId]);
    toast(`Subscribed to ${f.title}`); e.target.closest("button").replaceWith(h("span", { class: "ta done", title: "Subscribed" }, svgIcon("check")));
  })(); };
  return h("div", { class: "tile" },
    h("a", { class: "tile-link", href: "#", onclick: (e) => { e.preventDefault(); open(); } },
      h("span", { class: "art" }, h("img", { src: f.image || "/imageproxy/none", alt: "", loading: "lazy" }), f.rank ? h("span", { class: "rank" }, String(f.rank)) : null),
      h("b", {}, f.explicit ? [explicitMark(), " "] : null, f.title), h("small", {}, f.author)),
    h("div", { class: "tile-acts" }, h("button", { class: "ta main", title: "Subscribe", "aria-label": `Subscribe to ${f.title}`, onclick: sub }, svgIcon("add"))));
}
// A show's page, by its lasting key (Apple's id or the feed address).
const podcastPath = (key) => `${providerPath(PODCASTS.id)}/${enc(key)}`;
function podcastSubscriptionTile(show) {
  return h("a", { class: "tile", href: podcastPath(show.key || show.id) },
    h("span", { class: "art" }, h("img", { src: show.image || "/imageproxy/none", alt: "", loading: "lazy" }),
      show.new_episodes ? h("span", { class: "badge", title: `${show.new_episodes} new` }, String(show.new_episodes)) : null),
    h("b", {}, show.explicit ? [explicitMark(), " "] : null, show.title), h("small", {}, show.latest ? `Latest ${ago(show.latest)}` : show.author));
}
function addPodcastFeed(player) {
  return h("form", { class: "bar-row", onsubmit: act(async (event) => {
    event.preventDefault();
    const url = event.currentTarget.elements.url.value.trim();
    const result = await rpc(player, [PODCASTS.id, "subscribe", `url:${url}`]);
    location.hash = podcastPath(result.key || result.id);
  }) }, h("label", { class: "field" }, "RSS feed URL",
    h("input", { name: "url", class: "inp", type: "url", placeholder: "https://example.com/feed.xml", required: true })),
    h("button", { class: "btn" }, "Subscribe"));
}
async function subscribedPodcastsView() {
  const player = S.pid;
  const [subscriptions, progress, saved] = await Promise.all([
    rpc(player, [PODCASTS.id, "shows"]), rpc(player, [PODCASTS.id, "inprogress"]), savedFavourites(player),
  ]);
  if (subscriptions.blocked) return empty(subscriptions.blocked, "");
  return h("div", { class: "radio-overview" },
    h("section", {}, h("h2", {}, "Add a podcast by RSS"), addPodcastFeed(player)),
    continuingEpisodes((progress.episodes || []).map((episode) => episodeRow(episode, { art: true, saved }))),
    h("section", {}, h("h2", {}, "Subscribed podcasts"),
      (subscriptions.shows || []).length ? h("div", { class: "grid" }, subscriptions.shows.map(podcastSubscriptionTile))
        : h("p", { class: "muted" }, "No podcast subscriptions yet.")));
}
async function podcastsView(arg, sub) {
  const player = S.pid;
  if (arg && arg !== "browse") return podcastShowView(arg);
  const path = providerPath(APPLE_PODCASTS);
  const genre = arg === "browse" && sub ? Number(sub) : null;
  const chartArgs = (id) => [APPLE_PODCASTS, "chart", ...(id ? [`genre:${id}`] : [])];
  const [genres, chart] = await Promise.all([
    rpc(player, [APPLE_PODCASTS, "genres"]).catch(() => ({})),
    rpc(player, chartArgs(genre)).catch(() => ({})),
  ]);
  if (chart.blocked || genres.blocked) return empty(chart.blocked || genres.blocked, "");
  const categories = genres.genres || [];
  const chartGrid = (items, limit = items.length) => h("div", { class: "grid" }, items.slice(0, limit).map(showTile));
  const featured = arg ? [] : [1303, 1487, 1533].flatMap((id) => {
    const category = categories.find((g) => g.id === id);
    if (!category) return [];
    const group = h("section", { hidden: true });
    rpc(player, chartArgs(id)).then((data) => {
      if (!data.count) return;
      group.append(h("div", { class: "head radio-section-head" }, h("h2", {}, category.name), h("span", { class: "grow" }),
        h("a", { class: "btn quiet", href: `${path}/browse/${id}` }, "See chart")), chartGrid(data.results, 6));
      group.hidden = false;
    }).catch(() => {});
    return [group];
  });
  const categoryLinks = h("nav", { class: "chips radio-categories", "aria-label": "Podcast categories" }, categories.map((g) =>
    h("a", { class: "chip", href: `${path}/browse/${g.id}`, "aria-current": g.id === genre ? "page" : null }, g.name)));
  return h("div", { class: "podcast-discovery" },
    arg ? h("p", { class: "crumb" }, h("a", { href: path }, "Discover podcasts")) : null,
    h("section", {},
      h("div", { class: "head radio-section-head" },
        h("h2", {}, categories.find((g) => g.id === genre)?.name || "Top podcasts"), h("span", { class: "grow" }),
        !arg && chart.count > 12 ? h("a", { class: "btn quiet", href: `${path}/browse` }, "Full chart") : null),
      chart.count ? chartGrid(chart.results, arg ? chart.results.length : 12) : empty("This chart is unavailable", "Try another category or search for a podcast.")),
    categories.length ? h("section", {}, h("h2", {}, "Browse by category"), categoryLinks) : null,
    featured,
    !arg ? h("details", { class: "local-st" }, h("summary", {}, "Add a podcast by RSS address"),
      addPodcastFeed(player)) : null);
}
async function podcastShowView(id) {
  const P = S.pid;
  const [r, saved] = await Promise.all([rpc(P, [PODCASTS.id, "episodes", `id:${id}`]), savedFavourites(P)]);
  if (r.blocked) return empty(r.blocked, "");
  const sh = r.show;
  // Old links by local number move to the lasting key, so copied links last.
  if (sh.key && sh.key !== id) history.replaceState(null, "", podcastPath(sh.key));
  id = sh.key || id;
  const latest = r.episodes?.[0];
  // The show's artwork is the big art, as on an album page: the title, author
  // and buttons over it, the episodes beside the description where there's room.
  const hero = photoHero("cover-hero podcast-hero",
    h("p", { class: "crumb" }, h("a", { href: "#/radio" }, "Radio"), " · ", h("a", { href: providerPath(PODCASTS.id) }, "Podcasts")),
    h("h1", {}, sh.title),
    h("p", { class: "hero-name" }, [sh.author, r.count ? `${r.count} episode${r.count === 1 ? "" : "s"}` : null].filter(Boolean).join(", ")),
    h("div", { class: "bar-row hero-acts" },
      latest ? h("button", { class: "btn", onclick: () => epPlay(latest) }, svgIcon("play"), h("span", {}, latest.position_ms && !latest.finished ? "Continue latest" : "Play latest")) : null,
      favouriteToggle("show", [`id:${id}`], sh.title, { class: "btn quiet favourite-toggle", text: true,
        saved: saved?.has(`podcast:show:${id}`) ?? null }),
      h("button", { class: `btn keep-label ${sh.subscribed ? "quiet" : ""}`, "aria-pressed": String(sh.subscribed), title: sh.subscribed ? "Unsubscribe" : "Subscribe",
        onclick: act(async () => {
          await rpc(P, [PODCASTS.id, sh.subscribed ? "unsubscribe" : "subscribe", `id:${id}`]);
          toast(`${sh.subscribed ? "Unsubscribed from" : "Subscribed to"} ${sh.title}`); route();
        }) }, svgIcon(sh.subscribed ? "check" : "add"), h("span", {}, sh.subscribed ? "Subscribed" : "Subscribe"))));
  hero.setPhoto(sh.image);
  const episodes = r.count ? h("ol", { class: "list eps" }, r.episodes.map((e) => episodeRow(e, { showExplicit: sh.explicit, saved, art: true, onShow: true }))) : empty("No episodes", "This feed has no episodes yet, or none allowed on this player.");
  return h("div", { class: "hero-wrap" }, hero, splitPage("podcast-page", [
    sh.explicit ? h("p", { class: "show-flag" }, explicitMark(), " This show is marked explicit by its publisher.") : null,
    sh.description ? showDescription(sh.description) : null,
  ].filter(Boolean), h("section", { class: "split-side podcast-episodes" }, episodes)));
}

// ---------------------------------------------------------------- favourites
async function savedFavourites(player) {
  try {
    const result = await rpc(player, ["favorites", "items", 0, 500]);
    return new Set((result.loop_loop || []).filter((f) => f.personal).map((f) => f.url));
  } catch {
    return null;
  }
}

// Things with a page open it; the rest play.
function favouriteItem(f, player, places, style, ...label) {
  const [, kind, id] = f.url?.match(/^trill:(album|artist|genre|year|playlist):(\d+)$/) || [];
  const link = (href) => h("a", { class: style, href }, label);
  if (f.book) return bookCollection(places?.[id] || { id, title: f.name }, link(`#/book/${id}`));
  if (kind === "album") return albumCollection({ id, album: f.name }, link(`#/album/${id}`));
  if (kind === "playlist") return collection(link(`#/playlist/${id}`), f.name, [`playlist_id:${id}`]);
  if (kind) {
    const page = kind === "artist" ? id : `${kind}:${id}/${enc(f.name)}`;
    return collection(link(`#/artist/${page}`), f.name, [`${kind === "year" ? "year" : `${kind}_id`}:${id}`, `source:${f.name}`]);
  }
  if (f.url?.startsWith("podcast:show:")) return link(podcastPath(f.url.slice("podcast:show:".length)));
  if (f.id == null) return h("button", { class: style, onclick: playUrl(f.url, f.name) }, label);
  return h("button", { class: style, onclick: act(async () => {
    if (!player) throw new Error("Choose a player first");
    const guard = await playbackGuard(player);
    if (!guard) return;
    await rpc(player, ["favorites", "playlist", "play", ...guard, `item_id:${f.id}`]);
    toast(`Playing ${f.name}`);
    refreshStatus();
  }) }, label);
}
async function favouritesView() {
  const P = S.pid;
  const [fav, often] = await Promise.all([
    rpc(P, ["favorites", "items", 0, 500]),
    rpc(P, ["favorites", "suggest"]).catch(() => null),
  ]);
  const items = fav.loop_loop || [], suggested = often?.items || [];
  // How far through each book is, for its menu.
  const places = [...items, ...suggested].some((f) => f.book) ? (await bookPlaces(P)).prog : null;
  const change = (...command) => act(async () => { await rpc(P, ["favorites", ...command]); route(); });
  return h("div", {}, h("h1", {}, "Favourites"),
    h("p", { class: "muted" }, "Favourites you add are yours unless you share them with everyone."),
    items.length ? h("ul", { class: "list" }, items.map((f) => h("li", {}, h("span", { class: "n" }),
      favouriteItem(f, P, places, "main-col", h("b", {}, f.name), h("small", {}, !f.player ? "Everyone" : f.player.startsWith("u:") ? "Just you" : `Only on ${playerName(f.player)}`)),
      f.url?.startsWith("trill:playlist:") ? null
        : h("button", { class: "mini", onclick: change("share", `item_id:${f.id}`, `everyone:${f.player ? 1 : 0}`) }, f.player ? "Share with everyone" : "Just for me"),
      h("button", { class: "mini", onclick: change("delete", `item_id:${f.id}`) }, "Remove"))))
      : empty("No favourites yet", "Add songs, albums, artists, audiobooks, playlists and stations from their menus or from Now Playing."),
    suggested.length ? h("section", {}, h("h2", {}, S.me ? "You play these a lot" : `Played a lot on ${playerName(P)}`),
      h("ul", { class: "list" }, suggested.map((f) => h("li", {}, h("span", { class: "n" }),
        favouriteItem(f, P, places, "main-col", h("b", {}, f.name), h("small", {}, `${f.about}, played ${f.plays} times`)),
        h("button", { class: "mini", "aria-label": `Add ${f.name} to favourites`,
          onclick: change("item", `url:${f.url}`, `title:${f.name}`, "save:1") }, "Add"))))) : null);
}

// ---------------------------------------------------------------- now playing
function showNowPane(which) {
  store.set("nowPane", which);
  view.classList.toggle("show-words", which === "words");
  view.classList.toggle("show-queue", which === "queue");
  view.querySelectorAll(".now-panes button").forEach((b) => b.setAttribute("aria-pressed", String(b.dataset.pane === which)));
  const toggle = $(".now-pane-toggle", view);
  if (toggle) {
    const label = which === "queue" ? "Show lyrics" : "Show queue";
    toggle.setAttribute("aria-pressed", String(which === "queue"));
    toggle.setAttribute("aria-label", label);
    toggle.title = label;
  }
  if (which === "queue") {
    const items = $("#queue .queue-items"), cur = queueState?.cur ?? -1;
    if (items && cur >= 0) items.scrollTop = Math.max(0, queueState.rowTop(cur) - items.clientHeight / 3);
    queueState?.onScroll?.();
  } else tickLyrics(lyricTime(), true);
}

let nowTouch;
view.addEventListener("touchstart", (event) => {
  nowTouch = null;
  if (event.touches.length !== 1 || !view.classList.contains("now") || !(phone() || landscape())) return;
  const target = event.target;
  const inPane = !view.classList.contains("now-listening") && target.closest("#lyrics, #queue .queue-items");
  const onHeader = view.scrollTop === 0 && target.closest(".now-text, .book-cover, .book-identity")
    && !target.closest("button, a, input");
  if ((!inPane && !onHeader) || target.closest(".queue-drag, .x, input, .scrubber")) return;
  const { identifier, clientX, clientY } = event.touches[0];
  nowTouch = { identifier, clientX, clientY, at: performance.now(), inPane };
}, { passive: true });
view.addEventListener("touchcancel", () => { nowTouch = null; });
view.addEventListener("touchend", (event) => {
  const start = nowTouch;
  nowTouch = null;
  if (!start || performance.now() - start.at > 450 || !view.classList.contains("now")) return;
  const end = Array.from(event.changedTouches).find((touch) => touch.identifier === start.identifier);
  if (!end) return;
  const dx = Math.abs(end.clientX - start.clientX), dy = end.clientY - start.clientY;
  if (start.inPane && dx >= 48 && dx > Math.abs(dy) * 1.4) {
    event.preventDefault();
    showNowPane(view.classList.contains("show-queue") ? "words" : "queue");
  } else if (!start.inPane && dy >= 58 && dy > dx * 1.4 && view.scrollTop === 0) {
    event.preventDefault();
    closeNowPlaying();
  }
}, { passive: false });

function renderNow() {
  const st = S.status, cur = st?.playlist_loop?.[0];
  const stationProvider = providerForUrl(cur?.url);
  const podcast = podcastOf(st);
  if (st?.audiobook || podcast) { renderListeningNow(st.audiobook, podcast); return; }
  view.classList.remove("now-listening", "listening-pane", "show-words", "show-queue");
  // A station: on a phone its art goes large, as for a book, unless there are lyrics.
  const radio = !!stationProvider || !!(cur?.remote && !(st?.duration > 0));
  view.classList.toggle("now-radio", radio);
  if (!st) { view.replaceChildren(h("div", { class: "now-main" }, h("p", {}, "Choose a player to see what's playing."))); return; }
  const pane = store.get("nowPane") === "queue" ? "queue" : "words";
  view.classList.add(`show-${pane}`);
  const paneToggle = nowButton("queue", pane === "queue" ? "Show lyrics" : "Show queue",
    () => showNowPane(view.classList.contains("show-queue") ? "words" : "queue"),
    { class: "ico now-pane-toggle", "aria-controls": "queue lyrics", "aria-pressed": String(pane === "queue") });
  const controls = h("div", { class: "now-controls", id: "now-ctl" },
    scrubber("Position"),
    h("div", { class: "progress" }, h("span", { class: "t", "data-bind": "time" }, "0:00"), h("span", { class: "t", "data-bind": "dur" }, "0:00")),
    h("div", { class: "now-control-row" }, h("div", { class: "buttons" },
      nowButton("previous", "Previous", () => cmd(["playlist", "index", "-1"]), { "data-bind": "prev" }),
      nowPlayButton(),
      nowButton("nextTrack", "Next", () => cmd(["playlist", "index", "+1"]), { "data-bind": "next" })),
      paneToggle, nowVolumeButton("vol-btn")));
  fill(view,
    h("section", { class: "now-main" },
      h("div", { class: "now-art" }, h("img", { src: artOf(cur, 600), alt: "" }),
        h("div", { class: "now-text", style: `--now-art: url("${artOf(cur, radio ? 600 : 200)}")` },
        h("div", { class: "now-heading" }, h("h1", {}, cur ? cur.title : "Nothing playing"),
          stationProvider
            ? favouriteToggle("station", [`id:${cur.url.slice(stationProvider.prefix.length)}`,
              `title:${st.programme?.station || cur.artist || cur.title}`, `provider:${stationProvider.id}`], "Radio station")
            : cur && itemFavourite(cur) ? favouriteToggle(...itemFavourite(cur), cur.title) : null,
          S.admin && isPluginTrack(cur?.url) ? h("button", { class: "btn quiet keep-btn", type: "button", title: "Keep this song in the library",
                onclick: () => keepTrack(cur) }, svgIcon("download"), h("span", {}, "Keep")) : null),
        h("p", { class: "now-by" }, nowBy(st, cur)),
        h("p", { class: "dj-note", id: "dj-note", hidden: true }),
        (st.programme || cur?.programme) ? (() => { const pg = st.programme || cur.programme; return h("div", { class: "prog-info" },
          h("span", { class: "prog-when" }, `${pg.station}, ${clock(pg.start_ms)} to ${clock(pg.end_ms)}`),
          pg.title !== cur.title ? h("b", {}, pg.title) : null,
          pg.synopsis ? h("p", {}, pg.synopsis) : null); })() : null)),
      h("div", { class: "now-panes", role: "group", "aria-label": "Show" }, [["words", "Lyrics"], ["queue", "Queue"]].map(([key, label]) =>
        h("button", { type: "button", "data-pane": key, "aria-pressed": String(pane === key), onclick: () => showNowPane(key) }, label))),
      h("div", { class: "lyrics", id: "lyrics" }, h("p", { class: "none" }, cur ? "Looking for lyrics…" : "")),
      controls));
  // Whether there are words to show: a station without them has its art large.
  const words = $("#lyrics"), wordless = () => view.classList.toggle("no-words",
    words.childElementCount === 1 && words.firstElementChild.matches("p.none"));
  new MutationObserver(() => words.isConnected && wordless()).observe(words, { childList: true });
  wordless();
  loadLyrics(cur);
  loadDjNote();
}
function updateNow() {
  tickLyrics(lyricTime());
  tickListening();
}
const nowButton = (icon, label, onclick, options = {}) => h("button", {
  type: "button", class: "ico", "aria-label": label, title: label, onclick, ...options,
}, svgIcon(icon));
const nowPlayButton = () => nowButton("play", "Play", togglePlay, { class: "ico main", "data-bind": "play" });
const nowVolumeButton = (style) => {
  const button = wheelVolume(nowButton("volume", "Volume", null, { class: `ico ${style}`, popovertarget: "volpop" }));
  paintVolumeIcon(button);
  return button;
};
function skipSecondsButton(direction) {
  const back = direction < 0;
  return nowButton("skip30", back ? "Back 30 seconds" : "Forward 30 seconds", () => {
    const st = S.status;
    if (st?.audiobook) cmd(["bookseek", back ? "-30000" : "+30000"]);
    else if (podcastOf(st) && st.can_seek && st.duration > 0) {
      const destination = Math.max(0, Math.min(st.duration - .001, liveTime() + direction * 30));
      cmd(["time", String(destination)]);
    }
  }, { class: `ico skip-seconds${back ? " back" : ""}` });
}
const barSkipButtons = [-1, 1].map(skipSecondsButton);
for (const button of barSkipButtons) button.hidden = true;
$("#b-play").before(barSkipButtons[0]);
$("#b-play").after(barSkipButtons[1]);

function favouriteToggle(kind, tags, title, options = {}) {
  const player = S.pid;
  const request = (save) => rpc(player, ["favorites", kind, ...tags, ...(save == null ? [] : [`save:${save}`])]);
  let saved = options.saved;
  const label = options.text ? h("span", {}, options.text === "action" ? "Add to favourites" : "") : null;
  const update = (value) => {
    saved = value;
    const action = saved ? `Remove ${title} from favourites` : `Add ${title} to favourites`;
    button.setAttribute("aria-pressed", String(saved));
    button.setAttribute("aria-label", action);
    button.title = action;
    if (label) label.textContent = options.text === "action"
      ? saved ? "Remove from favourites" : "Add to favourites" : saved ? "Favourited" : "Favourite";
    options.onChange?.(value);
    button.disabled = false;
  };
  const button = nowButton("favourite", `Add ${title} to favourites`, act(async () => {
    button.disabled = true;
    try {
      const result = await request(saved ? 0 : 1);
      update(result.saved);
      toast(saved ? "Added to favourites" : "Removed from favourites");
    } finally {
      button.disabled = false;
    }
  }), { class: options.class ?? "ico favourite-toggle now-favourite", "aria-pressed": "false", disabled: true });
  if (label) button.append(label);
  if (saved != null) update(saved);
  else request().then((result) => update(result.saved)).catch(() => { button.hidden = true; });
  return button;
}
function favouriteOption(kind, tags, title, saved) {
  return (close) => {
    const button = favouriteToggle(kind, tags, title, {
      class: "menu-favourite", text: "action", saved, onChange: (value) => { saved = value; },
    });
    button.addEventListener("click", close);
    return button;
  };
}

// Audiobooks and podcasts. Laid out as Apple's players are: the cover, then
// what you're listening to, read left to right, then the position and
// controls. Chapters and the queue stay out of the way until asked for, in
// a side panel (on a phone, in place of the cover).
const bookLeft = (ms) => {
  const m = Math.max(0, Math.round(ms / 60000));
  return m < 1 ? "Less than a minute left" : m < 60 ? `${m} min left` : `${Math.floor(m / 60)} h ${m % 60} min left`;
};
// The open panel: chapters, the queue or neither. The queue has no panel
// here while it's docked beside every page.
function listeningPane() {
  const pane = store.get("listeningPane");
  if (pane === "chapters" && S.status?.audiobook) return pane;
  if (pane === "queue" && !bedtimeMode.on && !$(".app").classList.contains("queue-docked")) return pane;
  return "";
}
function showListeningPane(pane) {
  store.set("listeningPane", listeningPane() === pane ? "" : pane);
  syncQueue();
}
function paintListeningPane() {
  const nav = $(".book-navigation", view);
  if (!nav) return;
  const pane = listeningPane();
  view.classList.toggle("listening-pane", !!pane);
  nav.hidden = !pane;
  const chapters = $("#book-chapters", nav);
  if (chapters) chapters.hidden = pane !== "chapters";
  // The queue brings its own heading.
  const title = $("#listening-pane-title", nav);
  title.textContent = "Chapters";
  title.hidden = pane !== "chapters";
  for (const button of view.querySelectorAll("[data-pane]")) {
    button.setAttribute("aria-pressed", String(button.dataset.pane === pane));
    if (button.dataset.pane === "queue") button.hidden = bedtimeMode.on || $(".app").classList.contains("queue-docked");
  }
  if (pane === "chapters" && nav.dataset.shown !== "chapters") requestAnimationFrame(() => $("#book-now")?.updateChapters?.(S.status?.audiobook?.chapter, true));
  nav.dataset.shown = pane;
}

// Starting a bedtime story: one bar of what played last time, from when the
// listener last did something to where it stopped, to find the place they
// remember. The story is already playing from the usual few minutes back.
// Choosing a place, or five minutes of playing, brings the usual controls.
const awhile = (ms) => {
  const m = Math.round(Math.abs(ms) / 60000);
  return m < 60 ? `${m} min` : m % 60 ? `${Math.floor(m / 60)} h ${m % 60} min` : `${m / 60} h`;
};
function bedtimePicker(title, partAt, chapters) {
  let night = null, at = 0, holding = false, target = null, sent = 0;
  const range = h("input", { type: "range", min: 0, max: 1, step: 1000, "aria-label": "Where to start" });
  const since = h("b", {}), where = h("small", {});
  const first = h("span", {}), last = h("span", {});
  const clock = (secs) => new Date(secs * 1000).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
  const set = (el, text) => { if (el.textContent !== text) el.textContent = text; };
  const paint = () => {
    const after = at - night.touched_ms;
    const text = Math.abs(after) < 30000 ? "When you last touched it"
      : `${awhile(after)} ${after < 0 ? "before" : "after"} you last touched it`;
    set(since, text);
    set(where, [partAt(at), fmtMs(at)].filter(Boolean).join(" · "));
    range.setAttribute("aria-valuetext", `${text}, ${fmtMs(at)}`);
    if (Number(range.value) !== at) range.value = at;
    for (const { button, ms } of jumps) button.setAttribute("aria-pressed", String(Math.abs(after - ms) < 60000));
    const minutes = usualMinutes();
    usual.hidden = !S.me || minutes < 2 || minutes > 120 || minutes === S.prefs?.bedtime_asleep_min;
    set(usual, `Start ${minutes} min in every night`);
  };
  const go = (ms) => {
    at = Math.min(night.to_ms, Math.max(night.from_ms, Math.round(ms)));
    target = at; sent = Date.now();
    paint();
    cmd(["bookseek", String(at)]);
  };
  range.addEventListener("input", () => { holding = true; at = Number(range.value); paint(); });
  range.addEventListener("change", () => { holding = false; go(Number(range.value)); });
  // One press plays from that long after you last touched it: listen, and try
  // the next one until it's familiar.
  const jumps = [0, 5, 10, 15, 20, 30, 45, 60, 90, 120].map((minutes) => {
    const button = h("button", { type: "button", class: "btn", onclick: () => go(night.touched_ms + minutes * 60000) },
      minutes ? awhile(minutes * 60000) : "Start");
    return { button, ms: minutes * 60000 };
  });
  const jumpBar = h("div", { class: "bed-jumps", role: "group", "aria-label": "Time after you last touched it" }, jumps.map((j) => j.button));
  const marks = h("div", { class: "bed-marks", "aria-hidden": "true" });
  const usual = h("button", { type: "button", class: "btn quiet bed-usual", hidden: true, onclick: act(async () => {
    const minutes = usualMinutes();
    await savePrefs({ bedtime_asleep_min: minutes }, `Bedtime will start ${minutes} minutes after you last touched it`);
    paint();
  }) });
  const usualMinutes = () => Math.round((at - night.touched_ms) / 60000);
  const step = (minutes) => h("button", { type: "button", class: "btn quiet", "aria-label": `${minutes < 0 ? "Back" : "Forward"} ${Math.abs(minutes)} minutes`,
    onclick: () => go(at + minutes * 60000) }, `${minutes < 0 ? "−" : "+"}${Math.abs(minutes)} min`);
  const confirm = h("button", { type: "button", class: "btn bed-confirm", onclick: act(async () => {
    confirm.disabled = true;
    try {
      await rpc(S.pid, ["bedtime", "confirm"]);
      await refreshStatus();
    } finally { confirm.disabled = false; }
  }) }, svgIcon("bed"), "Sleep from here");
  const el = h("section", { class: "bed-pick", hidden: true, "aria-label": `Find your place in ${title}` },
    h("h2", {}, "What's the last bit you remember?"),
    h("p", { class: "bed-place" }, since, where),
    h("div", { class: "bed-line" }, marks, range),
    h("div", { class: "bed-ends" }, first, last),
    jumpBar,
    h("div", { class: "bed-steps" }, step(-5), step(-1), nowPlayButton(), step(1), step(5)),
    confirm, usual,
    h("p", { class: "bed-note" }, "Or leave it playing for 5 minutes."));
  // Follow the player, except while a finger is on the bar or a move is
  // still on its way.
  el.update = (next, ms) => {
    el.hidden = !next;
    if (!next) { night = null; return; }
    if (!night || night.from_ms !== next.from_ms || night.to_ms !== next.to_ms) {
      range.min = next.from_ms; range.max = next.to_ms;
      const from = next.ended - (next.to_ms - next.touched_ms) / 1000;
      first.textContent = next.from_ms < next.touched_ms ? "" : `Last touched, about ${clock(from)}`;
      last.textContent = `Stopped, ${clock(next.ended)}`;
      for (const { button, ms } of jumps) button.hidden = next.touched_ms + ms > next.to_ms;
      marks.replaceChildren();
    }
    night = next;
    if (!marks.childElementCount) marks.append(...chapters().filter((ms) => ms > night.from_ms && ms < night.to_ms)
      .map((ms) => h("i", { style: `--at:${(ms - night.from_ms) / (night.to_ms - night.from_ms)}` })));
    if (target != null && (Math.abs(ms - target) < 5000 || Date.now() - sent > 4000)) target = null;
    if (holding || target != null) return;
    at = Math.min(night.to_ms, Math.max(night.from_ms, Math.round(ms)));
    paint();
  };
  return el;
}

function renderListeningNow(book, podcast) {
  const player = S.pid;
  const key = JSON.stringify([player, book?.album_id, podcast?.url, podcast?.title, podcast?.artist, podcast?.artwork_url]);
  view.classList.remove("show-words", "show-queue");
  view.classList.remove("now-radio");
  view.classList.add("now-listening");
  const current = $("#book-now");
  if (current?.dataset.book === key) {
    tickListening();
    return;
  }
  const scrub = scrubber(book ? "Chapter position" : "Episode position");
  const chapters = book ? h("div", { class: "book-chapters", id: "book-chapters" }, h("p", {}, "Loading chapters…")) : null;
  const previous = nowButton("previous", book ? "Previous chapter" : "Previous in queue", () => jump(-1), { disabled: true });
  const next = nowButton("nextTrack", book ? "Next chapter" : "Next in queue", () => jump(1), { disabled: true });
  let parts = [];
  const seek = (part) => cmd(["bookseek", String(part.start_ms)]);
  const jump = (by) => {
    if (!book) { cmd(["playlist", "index", by < 0 ? "-1" : "+1"]); return; }
    const part = parts[(S.status?.audiobook?.chapter || 1) - 1 + by];
    if (part) seek(part);
  };
  const skips = [-1, 1].map(skipSecondsButton);
  const picker = book ? bedtimePicker(book.title, (ms) => parts.findLast((part) => ms >= part.start_ms)?.title, () => parts.map((part) => part.start_ms)) : null;
  const author = book ? book.author : podcast.artist;
  // Author and series become links once the book's details arrive.
  const authorLine = h("p", { class: "book-author" }, !book && showHref(podcast) ? h("a", { href: showHref(podcast) }, author) : author);
  const seriesLine = h("p", { class: "book-series", hidden: true });
  const paneButton = (pane, icon, label) => h("button", { type: "button", class: "ico book-pane-btn", "data-pane": pane,
    "aria-pressed": "false", "aria-controls": pane === "chapters" ? "book-chapters" : "queue", title: label,
    onclick: () => showListeningPane(pane) }, svgIcon(icon), h("span", {}, label));
  const panel = h("section", { id: "book-now", class: "book-now", "data-book": key },
    h("div", { class: "book-stage" },
    h("img", { class: "book-cover", src: artOf(S.status.playlist_loop?.[0], 600), alt: "" }),
    h("div", { class: "book-listening" },
      h("div", { class: "book-identity" },
        book ? h("p", { class: "book-chapter" }, h("span", { id: "chapter-number" }), h("span", { id: "chapter-title" })) : null,
        h("div", { class: "now-heading" },
          h("h1", {}, book ? h("a", { href: `#/book/${book.album_id}` }, book.title) : podcast.title),
          book ? favouriteToggle("album", [`album_id:${book.album_id}`], book.title) : podcast.url?.startsWith("podcast:ep:")
            ? favouriteToggle("episode", [`id:${podcast.url.slice("podcast:ep:".length)}`], podcast.title)
            : favouriteToggle("radio_episode", [`url:${podcast.url}`], podcast.title)),
        author ? authorLine : null,
        seriesLine),
      picker,
      // Position and controls: on a phone, at the bottom of the screen as
      // for any other playing. The player bar has them on a computer.
      h("div", { class: "book-player" },
        scrub,
        h("div", { class: "book-times" }, h("span", { id: "chapter-elapsed" }), h("span", { class: "book-left", id: "book-left-mobile" }), h("span", { id: "chapter-left" })),
        h("div", { class: "book-transport now-control-row" },
          h("div", { class: "buttons" }, previous, skips[0], nowPlayButton(), skips[1], next))),
      h("p", { class: "book-left", id: "book-left" }),
      h("div", { class: "book-actions" },
        book ? paneButton("chapters", "albumList", "Chapters") : null,
        sleepButton(player, S.status),
        nowVolumeButton("book-volume"),
        paneButton("queue", "queue", "Queue")))));
  panel.updatePicker = (night, ms) => {
    picker?.update(night, ms);
    panel.classList.toggle("picking", !!night);
  };
  panel.updateTransport = (st) => {
    if (book) return;
    previous.disabled = Number(st.playlist_cur_index) <= 0;
    next.disabled = Number(st.playlist_cur_index) + 1 >= Number(st.playlist_tracks);
    for (const button of skips) button.disabled = !st.can_seek || !st.duration;
  };
  panel.updateChapters = (chapter, centre) => {
    previous.disabled = !parts[chapter - 2];
    next.disabled = !parts[chapter];
    const was = chapters.querySelector('[aria-current="true"]');
    const active = chapters.querySelector(`[data-chapter="${chapter}"]`);
    if (was !== active) was?.removeAttribute("aria-current");
    if (!active) return;
    active.setAttribute("aria-current", "true");
    // Keep the playing chapter in view as the list opens and as chapters change.
    if ((centre || was !== active) && !chapters.hidden && chapters.clientHeight) {
      chapters.scrollTop += active.getBoundingClientRect().top - chapters.getBoundingClientRect().top - chapters.clientHeight / 2 + active.offsetHeight / 2;
    }
  };
  const nav = h("aside", { class: "book-navigation", hidden: true },
    h("h2", { class: "book-pane-title", id: "listening-pane-title" }), chapters);
  fill(view, panel, nav);
  syncQueue();
  tickListening();
  if (!book) return;
  rpc(player, ["bookinfo", `album_id:${book.album_id}`]).then((info) => {
    if (!panel.isConnected) return;
    if (info.author_id && info.author) fill(authorLine, h("a", { href: `#/books/${info.author_id}` }, info.author));
    if (info.series?.name) {
      fill(seriesLine, info.series.part ? `Book ${info.series.part} of ` : "Part of ", h("a", { href: `#/series/${enc(info.series.name)}` }, info.series.name));
      seriesLine.hidden = false;
    }
    parts = info.parts || [];
    fill(chapters, parts.length ? h("ol", {}, parts.map((part, i) => h("li", {},
      h("button", { type: "button", "data-chapter": i + 1, onclick: () => seek(part) },
        h("span", { class: "chapter-index" }, String(i + 1)), h("b", {}, part.title), h("span", { class: "chapter-length" }, fmtMs(part.duration_ms))))))
      : h("p", {}, "No chapters available."));
    panel.updateChapters(S.status.audiobook.chapter, true);
  }).catch((e) => { chapters.textContent = e.message; });
}

function tickListening() {
  const st = S.status, book = st?.audiobook, panel = $("#book-now");
  const whole = book ? Math.min(book.duration_ms, Math.max(0, (book.position_ms ?? 0) + (liveTime() - (st.time || 0)) * 1000)) : 0;
  // A book in the queue is one row, with the time left in it.
  const queued = $("#queue-book-left");
  const place = queued && book ? `Chapter ${book.chapter} of ${book.chapters} · ${bookLeft(book.duration_ms - whole)}` : "";
  if (place && queued.textContent !== place) queued.textContent = place;
  if (!panel || !(book || podcastOf(st))) return;
  const segment = String(book ? book.chapter : st.playlist_cur_index);
  if (panel.dataset.chapter !== segment) {
    panel.dataset.chapter = segment;
    if (book) {
      $("#chapter-number").textContent = book.chapters > 1 ? `Chapter ${book.chapter} of ${book.chapters}` : "";
      panel.updateChapters(book.chapter);
    }
  }
  if (book) {
    // The chapter's own name, when it has one worth showing.
    const title = st.playlist_loop?.[0]?.title || "";
    // ("Chapter 7: Night Market" is shown as "Night Market" beside "Chapter 7 of 24".)
    const name = title.trim().replace(/^(chapter|part|track)?\s*\d+\s*([:.–—-]\s*|$)/i, "");
    const named = name && title !== book.title ? name : "";
    const heading = $("#chapter-title");
    if (heading.textContent !== named) heading.textContent = named;
  }
  panel.updateTransport(st);
  panel.updatePicker(book?.last_night, whole);
  // The sleep timer is set from other places too: follow its deadline.
  const secs = Number(st.will_sleep_in ?? st.sleep ?? 0);
  const sleepKey = String(secs > 0 ? Math.round((Date.now() + secs * 1000) / 60000) : 0);
  const sleep = $(".book-actions .sleepq", panel);
  if (sleep && panel.dataset.sleep !== sleepKey) {
    if (panel.dataset.sleep != null) sleep.replaceWith(sleepButton(S.pid, st));
    panel.dataset.sleep = sleepKey;
  }
  const duration = st.duration || 0;
  const elapsed = Math.min(duration, liveTime());
  const position = S.scrubPreview != null ? S.scrubPreview * duration : elapsed;
  const show = (id, text) => { const el = $(id); if (el.textContent !== text) el.textContent = text; };
  show("#chapter-elapsed", fmt(position));
  show("#chapter-left", duration ? `−${fmt(Math.max(0, duration - position))}` : "");
  const left = book
    ? bookLeft(book.duration_ms - Math.min(book.duration_ms, Math.max(0, whole + (position - elapsed) * 1000)))
    : duration ? bookLeft((duration - position) * 1000) : "";
  for (const id of ["book-left", "book-left-mobile"]) if ($(`#${id}`).textContent !== left) $(`#${id}`).textContent = left;
}
// The queue can grow to thousands of songs, so it's a virtual list: the
// full scroll height is kept, but only rows near the screen exist, and their
// data is fetched a page at a time.
const QROW = 52, QHEAD = 34, QPAGE = 100;
let queueState = null;
const widePlayer = matchMedia("(width > 1200px)");
const queuePanel = h("aside", { class: "queue", id: "queue", "aria-label": "Queue" });
// A single queue follows the player. Moving it at the breakpoint keeps the
// loaded pages and doesn't require re-routing the main view or reloading lyrics.
function syncQueue() {
  const docked = widePlayer.matches && !bedtimeMode.on && (!mobile || mobile.online && !mobile.local);
  const app = $(".app");
  app.classList.toggle("queue-docked", docked);
  const now = view.classList.contains("now") && !mobile?.local && !!S.status;
  const nav = now && $(".book-navigation", view);
  const host = docked ? app : now ? nav || view : null;
  if (!host) {
    queuePanel.remove();
    if (queueState) {
      queueState = null;
      queuePanel.replaceChildren();
    }
    return;
  }
  // Beside an audiobook or podcast, the queue shows only when asked for.
  if (nav) paintListeningPane();
  queuePanel.hidden = !docked && !!nav && listeningPane() !== "queue";
  const detached = !queuePanel.isConnected;
  if (queuePanel.parentNode !== host) host.append(queuePanel);
  if (!S.status || !S.pid) {
    queueState = null;
    queuePanel.request = null;
    fill(queuePanel, h("p", { class: "queue-empty" }, S.pid ? "Waiting for the player…" : "Choose a player to see its queue."));
    return;
  }
  if (queuePanel.hidden) return;
  // The single live status item sits outside the saved queue. Don't offer
  // edits against its synthetic index (which would edit the first real song).
  if (S.status.live_input) {
    queueState = null;
    queuePanel.request = null;
    const count = S.status.suspended_tracks;
    const label = count ? `After sharing, press Play to resume your queue (${count} ${count === 1 ? "item" : "items"}).` : "Your queue is empty.";
    if (queuePanel.lastElementChild?.textContent !== label) {
      fill(queuePanel, h("h2", {}, "Queue"), h("p", { class: "queue-empty" }, label));
    }
    return;
  }
  if (detached || queueState?.player !== S.pid || queueState.revision !== S.status.queue_revision) {
    loadQueue(S.status);
  } else {
    queueState.updateModes(S.status);
  }
}
widePlayer.addEventListener("change", syncQueue);
new ResizeObserver(() => queueState?.onScroll?.()).observe(queuePanel);
syncQueue();

async function loadQueue(status) {
  const q = queuePanel, player = S.pid; if (!q.isConnected || q.hidden || !player) return;
  const request = q.request = Symbol();
  // Live status already carries the section boundaries and edit revision.
  const st = status || await rpc(player, ["status", "-", 1]).catch(() => null);
  if (!st || !q.isConnected || S.pid !== player || request !== q.request) return;
  const n = Number(st.playlist_tracks || 0), cur = Number(st.playlist_cur_index ?? -1);
  const sections = [...(st.queue_sections || [])];
  if (n && sections[0]?.start !== 0) sections.unshift({ start: 0, kind: "history" });
  const labels = { history: "History", current: "Now Playing", manual: "Queue",
    source: ["Continue Playing", st.queue_source].filter(Boolean).join(" · "),
    after: st.queue_key?.startsWith("book:") ? "After This Book" : "Queued After Source", auto: "Autoplay" };
  const first = st.queue_finished ? n : st.queue_pending ? cur : cur + 1;
  const bookSource = st.queue_key?.startsWith("book:") || st.audiobook;
  const movable = i => i >= first && i < n && (!bookSource || i >= sections.find(section => section.kind === "after")?.start);
  // A book playing from its own queue is one row, not a row per file: its
  // other files (and what's been played before it) are left out.
  let hidden = [], bookAt = null;
  if (st.queue_key?.startsWith("book:")) {
    const at = st.audiobook && sections.some(section => section.kind === "current") ? cur
      : sections.find(section => section.kind === "source")?.start;
    if (at != null && at < n) {
      bookAt = at;
      sections.forEach((section, k) => {
        if (!["history", "source"].includes(section.kind) && !(section.kind === "current" && st.audiobook)) return;
        const lo = section.start, hi = sections[k + 1]?.start ?? n;
        if (lo <= at && at < hi) hidden.push([lo, at], [at + 1, hi]);
        else hidden.push([lo, hi]);
      });
      hidden = hidden.filter(([lo, hi]) => hi > lo).sort((a, b) => a[0] - b[0]);
    }
  }
  // Rows on screen (slots) and queue positions, either side of those left out.
  const slot = i => { let s = i; for (const [lo, hi] of hidden) { if (lo >= i) break; s -= Math.min(hi, i) - lo; } return s; };
  const indexAt = s => { let i = s; for (const [lo, hi] of hidden) { if (lo <= i) i += hi - lo; else break; } return i; };
  const shown = slot(n);
  const headed = sections.filter((section, k) => slot(sections[k + 1]?.start ?? n) > slot(section.start));
  const rowTop = i => slot(i) * QROW + headed.filter(section => section.start <= i).length * QHEAD;
  const rowAt = y => {
    let lo = 0, hi = shown;
    while (lo < hi) {
      const mid = (lo + hi) >> 1;
      if (rowTop(indexAt(mid)) + QROW / 2 < y) lo = mid + 1;
      else hi = mid;
    }
    return indexAt(Math.min(lo, shown - 1));
  };
  const pages = new Map(), loading = new Set();
  const list = h("ol", { class: "vlist", style: `height:${shown * QROW + headed.length * QHEAD}px` });
  const items = h("div", { class: "queue-items" }, n ? list : h("p", { class: "queue-empty" }, "The queue is empty."));
  const nodes = new Map();
  const oldScroll = queueState?.player === player && queueState.cur === cur ? queueState.scroll : null;
  queueState = { n, cur, list, player, revision: st.queue_revision, rowTop };
  const stamp = st.queue_revision ? [`queue_revision:${st.queue_revision}`] : [`queue_stamp:${st.playlist_timestamp}`];
  const edit = async (...command) => {
    if (S.pid !== player || !list.isConnected) return;
    try { return await rpc(player, ["playlist", ...command, ...stamp]); }
    finally { if (player === S.pid) await refreshStatus(); }
  };
  const clearRequests = h("button", { type: "button", "aria-label": "Clear manually queued tracks",
    onclick: act(async () => {
      const result = await edit("clearmanual");
      if (result) toast(`Cleared ${result.removed} queued ${result.removed === 1 ? "track" : "tracks"}`);
    }) }, "Clear queued");
  const requested = sections.find(section => ["manual", "after"].includes(section.kind));
  headed.forEach(section => {
    list.append(h("li", { class: "queue-section", style: `top:${rowTop(section.start) - QHEAD}px;height:${QHEAD}px` },
      h("h3", { title: labels[section.kind] }, labels[section.kind]), section === requested && clearRequests));
  });
  const jump = (i, title) => act(async () => {
    const status = S.pid === player && S.status ? S.status : st;
    const current = Number(status.playlist_cur_index ?? cur);
    const skip = i - current;
    const guard = [];
    if ((status.keep_queue ?? st.keep_queue) && current >= 0 && skip > 0) {
      if (!await ask(`Skip ahead ${skip} ${skip === 1 ? "track" : "tracks"} and play “${title}”?`)) return;
      guard.push(`from_index:${current}`);
    }
    if (S.pid !== player || !list.isConnected) return;
    try { await rpc(player, ["playlist", "index", i, ...stamp, ...guard]); }
    catch (error) {
      if (S.pid === player) await refreshStatus();
      throw error;
    }
    if (!S.live && S.pid === player) await refreshStatus();
  })();
  // On phones the audiobook and podcast queues can scroll with the page.
  const scroller = () => getComputedStyle(items).overflowY === "auto" ? items : view;
  // Drag a row by its artwork to move it; the rows it passes make room.
  const startDrag = (e, i, li) => {
    if (e.button || !e.isPrimary || !movable(i)) return;
    e.preventDefault();
    const grip = e.currentTarget, sc = scroller();
    const grabOff = e.clientY - li.getBoundingClientRect().top;
    let to = i, y = e.clientY, raf = 0;
    try { grip.setPointerCapture(e.pointerId); } catch {}
    li.classList.add("dragging");
    const place = () => {
      const top = Math.max(rowTop(first), Math.min(rowTop(n - 1), y - list.getBoundingClientRect().top - grabOff));
      li.style.top = `${top}px`;
      to = movable(rowAt(top)) ? rowAt(top) : i;
      for (const [j, el] of nodes) if (el !== li) {
        const s = i < to && j > i && j <= to ? -1 : to < i && j >= to && j < i ? 1 : 0;
        el.style.transform = s ? `translateY(${rowTop(j + s) - rowTop(j)}px)` : "";
      }
    };
    // Near the top or bottom edge, the list scrolls along.
    const tick = () => {
      const r = sc === view ? { top: 0, bottom: innerHeight } : sc.getBoundingClientRect();
      const d = y < r.top + 56 ? -12 : y > r.bottom - 56 ? 12 : 0;
      if (d) { sc.scrollTop += d; render(); place(); }
      raf = requestAnimationFrame(tick);
    };
    raf = requestAnimationFrame(tick);
    const move = (ev) => { y = ev.clientY; place(); };
    const end = act(async (ev) => {
      cancelAnimationFrame(raf);
      for (const event of ["pointerup", "pointercancel", "lostpointercapture"]) grip.removeEventListener(event, end);
      grip.removeEventListener("pointermove", move);
      li.classList.remove("dragging");
      li.style.top = `${rowTop(i)}px`;
      for (const el of nodes.values()) el.style.transform = "";
      if (ev.type !== "pointerup" || to === i || !list.isConnected || S.pid !== player) return;
      await edit("move", i, to);
    });
    grip.addEventListener("pointermove", move);
    for (const event of ["pointerup", "pointercancel", "lostpointercapture"]) grip.addEventListener(event, end);
  };
  const row = (i, it) => {
    const chapter = bookSource && it.queue_role === "source";
    const favourite = !chapter && itemFavourite(it);
    const move = to => act(() => edit("move", i, to));
    const menu = close => [
      menuHeading(it.title, it.artist),
      movable(i) && movable(i - 1) && menuChoice("Move Up", close, move(i - 1)),
      movable(i) && movable(i + 1) && menuChoice("Move Down", close, move(i + 1)),
      favourite && favouriteOption(...favourite, it.title)(close),
      !chapter && Number(it.id) >= 0 && moreLikeActions(close, it, player, stamp),
    ];
    const more = !chapter && rowOptions(it.title, "Queue item options", menu);
    const li = h("li", { class: i === cur && !st.queue_pending && !st.queue_finished ? "cur" : "", style: `top:${rowTop(i)}px` },
      h("img", { class: movable(i) ? "queue-drag" : "", src: artOf(it, 80), alt: "", loading: "lazy", draggable: "false",
        title: movable(i) ? "Drag to move" : null, onpointerdown: e => startDrag(e, i, li) }),
      h("div", { class: "qt" }, h("button", { class: "q", onclick: () => jump(i, it.title) }, h("b", {}, it.explicit == 1 ? [explicitMark(), " "] : null, it.title)),
        h("small", {}, it.artist_id && Number(it.id) >= 0 && !chapter ? h("a", { href: `#/artist/${it.artist_id}` }, it.artist) : it.artist || "")),
      more, !chapter && h("button", { class: "x", "aria-label": `Remove ${it.title}`, onclick: act(() => edit("delete", i)) }, svgIcon("close")));
    return more ? itemGestures(li, more, menu) : li;
  };
  // The book: its cover, title and how far through it is. Tapping the book
  // that's playing opens its chapters.
  const bookRow = (i, it) => {
    const book = i === cur && st.audiobook;
    const open = () => {
      if (!book) { jump(i, it.album || it.title); return; }
      store.set("listeningPane", "chapters");
      if (location.hash.startsWith("#/now")) syncQueue();
      else location.hash = "#/now";
    };
    const li = h("li", { class: `queue-book${i === cur && !st.queue_pending && !st.queue_finished ? " cur" : ""}`, style: `top:${rowTop(i)}px` },
      h("img", { src: artOf(it, 80), alt: "", loading: "lazy", draggable: "false" }),
      h("div", { class: "qt" }, h("button", { class: "q", title: book ? "Show chapters" : null, onclick: open },
        h("b", {}, book ? book.title : it.album || st.queue_source || it.title)),
        h("small", { id: book ? "queue-book-left" : null }, book ? `Chapter ${book.chapter} of ${book.chapters}` : it.artist || "")));
    if (book) queueMicrotask(tickListening);
    return li;
  };
  const fetchPage = async (pg) => {
    if (pages.has(pg) || loading.has(pg)) return;
    loading.add(pg);
    const r = await rpc(player, ["status", pg * QPAGE, QPAGE, "tags:adlcKseSE"]).catch(() => null);
    loading.delete(pg);
    if (!r || queueState?.list !== list || S.pid !== player || !list.isConnected) return;
    if (r.queue_revision !== st.queue_revision) { loadQueue(); return; }
    pages.set(pg, r.playlist_loop || []);
    render();
  };
  const render = () => {
    if (!list.isConnected) return;
    const sc = scroller();
    const top = sc.scrollTop - (list.getBoundingClientRect().top - sc.getBoundingClientRect().top + sc.scrollTop);
    const from = Math.max(0, slot(rowAt(top)) - 15), to = Math.min(shown, slot(rowAt(top + sc.clientHeight)) + 16);
    for (const [i, el] of nodes) if ((slot(i) < from || slot(i) >= to) && !el.classList.contains("dragging")) { el.remove(); nodes.delete(i); }
    for (let s = from; s < to; s++) {
      const i = indexAt(s);
      if (nodes.has(i)) continue;
      const pg = Math.floor(i / QPAGE), it = pages.get(pg)?.[i - pg * QPAGE];
      if (!it) { fetchPage(pg); continue; }
      const el = i === bookAt ? bookRow(i, it) : row(i, it); nodes.set(i, el); list.append(el);
    }
  };
  // "Protect": playing something adds it to the end instead of replacing all this.
  let protect = !!(st.keep_queue ?? S.status?.keep_queue);
  const setProtect = act(async () => {
    const keep = !protect;
    const result = await api("PUT", `/api/players/${enc(player)}/prefs`, { keep_queue: keep });
    if (!result.ok) throw new Error(result.error || "Couldn't protect the queue");
    protect = keep;
    paintProtect();
    if (S.pid === player && S.status) S.status.keep_queue = keep;
    toast(keep ? "Queue protected" : "Queue no longer protected");
    await refreshStatus();
  });
  const clear = act(async () => {
    if (!await ask("Clear the queue and stop playback?")) return;
    if (S.pid !== player) return;
    await rpc(player, ["playlist", "clear", ...stamp]);
    await refreshStatus();
  });
  // Queues saved when something replaced them, to put one back.
  const earlier = act(async (anchor) => {
    const r = await rpc(player, ["queuehistory", "items"]);
    const queues = r.queues || [];
    openMoreMenu(anchor, (close) => queues.length ? queues.map((saved) => h("button", { type: "button", onclick: () => { close(); restoreQueue(player, saved); } },
      h("span", {}, [saved.title, saved.artist].filter(Boolean).join(" · ") || "Queue"),
      h("small", {}, `${saved.count} ${saved.count === 1 ? "item" : "items"} · ${saved.reason === "moved" ? "set aside for a moved queue" : saved.reason === "restored" ? "replaced by an earlier queue" : saved.reason} ${ago(saved.saved)}`)))
      : [h("p", { class: "muted" }, "No earlier queues yet.")]);
  });
  const option = (close, icon, label, note, run, extra = {}) => h("button", { type: "button", class: "menu-option", onclick: () => { close(); run(); }, ...extra },
    icon ? svgIcon(icon) : h("i", {}), h("span", {}, label, note ? h("small", {}, note) : null));
  const queueMenu = nowButton("more", "Queue options", () => openMoreMenu(queueMenu, (close) => [
    option(close, protect ? "check" : "shield", "Protect this queue", "What you play goes on the end instead of replacing it", setProtect, { "aria-pressed": String(protect) }),
    option(close, "history", "Earlier queues", null, () => earlier(queueMenu)),
    S.me ? option(close, "save", "Save as a playlist", null, () => savePlaylistDialog(player, stamp), { disabled: !n }) : null,
    option(close, "clear", "Clear the queue", null, clear, { disabled: !n }),
  ]), { "aria-expanded": "false" });
  // A lit shield on the button says the queue is protected.
  const paintProtect = () => {
    queueMenu.replaceChildren(svgIcon(protect ? "shield" : "more"));
    queueMenu.classList.toggle("lit", protect);
    queueMenu.title = protect ? "Queue options (protected)" : "Queue options";
    queueMenu.setAttribute("aria-label", queueMenu.title);
  };
  paintProtect();
  let repeat = Number(st["playlist repeat"] ?? 0);
  const REPEATS = [[0, null, "Don't repeat"], [1, "repeatOne", "Repeat this"], [2, "repeat", "Repeat the queue"]];
  const repeatButton = nowButton("repeat", "Repeat", () => openMoreMenu(repeatButton, (close) => REPEATS.map(([mode, , name]) =>
    option(close, mode === repeat ? "check" : null, name, null, act(async () => {
      await rpc(player, ["playlist", "repeat", mode]);
      updateRepeat(mode);
      if (S.pid === player) await refreshStatus();
    }), { "aria-pressed": String(mode === repeat) }))), { disabled: !n, "aria-expanded": "false" });
  const updateRepeat = (mode) => {
    repeat = mode;
    const [, icon, name] = REPEATS[mode] || REPEATS[0];
    repeatButton.replaceChildren(svgIcon(icon || "repeat"));
    repeatButton.classList.toggle("lit", mode > 0);
    repeatButton.title = mode ? name : "Repeat";
    repeatButton.setAttribute("aria-label", mode ? `Repeat: ${name}` : "Repeat: off");
  };
  updateRepeat(repeat);
  const modeButton = (label, title, pref, target, active, icon) => h("button", {
    class: "ico queue-mode", type: "button", title,
    "aria-label": `${label} mode`, "aria-description": icon ? title : null,
    "aria-pressed": String(active), disabled: !canEditPlayer(target),
    onclick: act(async (event) => {
      const button = event.currentTarget;
      const enabled = button.getAttribute("aria-pressed") !== "true";
      button.disabled = true;
      try {
        if (pref === "dstm") {
          await rpc(player, ["playlist", "mode", enabled ? "on" : "off"]);
        } else {
          const result = await api("PUT", `/api/players/${enc(target)}/prefs`, { [pref]: enabled });
          if (!result.ok) throw new Error(result.error || `Couldn't change ${label} mode`);
        }
        button.setAttribute("aria-pressed", String(enabled));
        if (S.pid === player) await refreshStatus();
      } finally { button.disabled = !canEditPlayer(target); }
    })
  }, icon ? svgIcon(icon) : label);
  const dj = modeButton("DJ", "Keep playing similar music in this queue", "dstm", st.sync_master || player, st["playlist mode"] === "on", "dj");
  const baby = modeButton("Baby", "Remove explicit tracks from this queue, refuse new ones, and keep them out of automatic selections.", "baby_mode", player, !!st.baby_mode, "baby");
  queueState.updateModes = (status) => {
    updateRepeat(Number(status?.["playlist repeat"] ?? repeat));
    if (status?.["playlist mode"]) dj.setAttribute("aria-pressed", String(status["playlist mode"] === "on"));
    if (status?.baby_mode != null) baby.setAttribute("aria-pressed", String(status.baby_mode));
  };
  fill(q, h("header", { class: "queue-head" }, h("h2", {}, "Queue"),
    h("div", { class: "queue-tools" }, sleepButton(player, st), repeatButton, dj, baby, queueMenu)),
    items);
  let raf = 0;
  const onScroll = () => { if (!raf) raf = requestAnimationFrame(() => { raf = 0; render(); }); };
  items.onscroll = () => { if (queueState?.list === list) queueState.scroll = items.scrollTop; onScroll(); };
  if (!view._queueScroll) {
    view._queueScroll = true;
    view.addEventListener("scroll", () => {
      if (view.contains(queuePanel)) queueState?.onScroll();
    }, { passive: true });
  }
  queueState.onScroll = onScroll;
  // Open the panel around the current song (not on phones, where the queue
  // sits below the lyrics and the page shouldn't jump).
  if (cur >= 0 && scroller() === items) items.scrollTop = oldScroll ?? Math.max(0, rowTop(cur) - items.clientHeight / 3);
  if (n) await fetchPage(Math.floor(Math.max(cur, 0) / QPAGE));
  render();
}
async function loadLyrics(cur) {
  const box = $("#lyrics"); if (!box || !cur) return;
  if (S.status?.live_input) {
    fill(box, h("p", { class: "none" }, "Control playback on the sending device."));
    return;
  }
  const tour = await tourNow(cur);
  if (!$("#lyrics") || S.status?.playlist_loop?.[0]?.id !== cur.id) return;
  if (tour?.stop) { S.lyrics.id = `tour\n${S.tourNow.key}`; renderTourStop(box, tour); return; }
  const remote = Number(cur.id) < 0;
  if (remote && !cur.song_start_ms) return loadNotes(box, cur);
  // A classical piece: programme notes instead of lyrics.
  if (!remote && S.classical) {
    if (S.classicalNotes?.track_id !== Number(cur.id)) {
      const n = await rpc("", ["classical", "notes", `track_id:${cur.id}`]).catch(() => null);
      if (S.status?.playlist_loop?.[0]?.id !== cur.id) return;
      S.classicalNotes = n?.track_id ? n : { track_id: Number(cur.id), none: true };
    }
    if (!S.classicalNotes.none && await loadProgrammeNotes(box, cur)) return;
  }
  const key = remote ? `${cur.artist}\n${cur.title}` : cur.id;
  if (S.lyrics.id !== key) {
    S.lyrics = { id: key, data: null };
    S.lyrics.data = await rpc("", remote ? ["lyrics", `artist:${cur.artist}`, `title:${cur.title}`] : ["lyrics", `track_id:${cur.id}`]).catch(() => null);
    if (S.lyrics.id !== key) return;
  }
  const d = S.lyrics.data;
  const choose = remote || !canChooseLyrics() ? [] : [h("div", { class: "lyrics-choose" },
    h("button", { type: "button", onclick: () => lyricsDialog([cur.title, cur.artist].filter(Boolean).join(", "), [{ id: cur.id, title: cur.title }]) }, "Choose lyrics…"))];
  if (!d || (!d.synced?.length && !d.plain)) { box.className = "lyrics"; box.replaceChildren(h("p", { class: "none" }, "No lyrics for this song."), ...choose); return; }
  if (d.synced?.length) {
    box.className = "lyrics"; box.replaceChildren(...d.synced.map((l) => h("p", { "data-ms": l.ms }, l.text || "♪")), ...choose); tickLyrics(lyricTime(), true);
    // Radio: the delay before audio reaches you can't be measured exactly,
    // so it can be tuned by ear. It's remembered for every station.
    if (remote && providerForUrl(cur.url)) $("#sync-nudge")?.remove(), box.after(h("div", { class: "sync-nudge", id: "sync-nudge" }, h("span", {}, "Lyrics out of time?"),
      h("button", { onclick: () => nudgeLyrics(1000) }, "They're early"), h("button", { onclick: () => nudgeLyrics(-1000) }, "They're late")));
  }
  else { box.className = "lyrics plain"; box.replaceChildren(...d.plain.split("\n").map((l) => h("p", {}, l || " ")), ...choose); }
}
// A recorded programme or podcast episode has no lyrics: show its
// description there instead. Feeds often send HTML; only its text is used.
async function loadNotes(box, cur) {
  const key = `notes\n${cur.url}`;
  box.className = "lyrics";
  if (S.lyrics.id !== key) {
    S.lyrics = { id: key, data: null };
    box.replaceChildren();
    S.lyrics.data = cur.url ? await rpc("", ["episodenotes", `url:${cur.url}`]).catch(() => null) : null;
    if (S.lyrics.id !== key) return;
  }
  const text = notesText(S.lyrics.data?.description || "");
  if (!text) { box.replaceChildren(h("p", { class: "none" }, "")); return; }
  box.className = "lyrics plain notes";
  box.replaceChildren(...text.split(/\n{2,}/).map((para) => h("p", {}, para)));
}
function notesText(raw) {
  if (!/<[a-z!/]/i.test(raw)) return raw.trim();
  const doc = new DOMParser().parseFromString(raw.replace(/<br\s*\/?>/gi, "\n").replace(/<\/(p|div|li|h\d)>/gi, "\n\n"), "text/html");
  return (doc.body.textContent || "").replace(/[ \t]+\n/g, "\n").replace(/\n{3,}/g, "\n\n").trim();
}
function rowOptions(title, label, content) {
  return h("button", { class: "row-options", type: "button", title: label,
    "aria-label": `Options for ${title}`, "aria-expanded": "false",
    onclick: (event) => openMoreMenu(event.currentTarget, content),
  }, svgIcon("more"));
}
function openMoreMenu(anchor, content) {
  let menu = $("#moremenu");
  if (!menu) {
    menu = h("div", { id: "moremenu", class: "moremenu", popover: "", onbeforetoggle: (event) => {
      if (event.newState === "closed") menu.anchor?.setAttribute("aria-expanded", "false");
    } });
  }
  if (menu.matches(":popover-open")) {
    menu.hidePopover();
    if (menu.anchor === anchor) return;
  }
  if (!anchor.isConnected) return;
  const parent = anchor.closest("dialog") || document.body;
  if (menu.parentElement !== parent) parent.append(menu);
  menu.anchor = anchor;
  fill(menu, content(() => menu.hidePopover()));
  menu.showPopover({ source: anchor });
  $("button:not(:disabled)", menu)?.focus({ preventScroll: true });
  anchor.setAttribute("aria-expanded", "true");
  const r = anchor.getBoundingClientRect(), mh = menu.offsetHeight, mw = menu.offsetWidth;
  menu.style.top = `${Math.max(8, Math.min(r.bottom + 4, innerHeight - mh - 8))}px`;
  menu.style.left = `${Math.max(8, Math.min(r.right - mw, innerWidth - mw - 8))}px`;
}
// Sleep timer, from the queue: the server fades the player out and switches
// it off when the time is up, so it works with this device closed.
function sleepButton(player, st) {
  const secs = Number(st.will_sleep_in ?? st.sleep ?? 0);
  let deadline = secs > 0 ? Date.now() + secs * 1000 : null;
  const left = h("span", { class: "sleep-left" });
  const button = h("button", { type: "button", class: "ico sleepq", title: "Sleep timer", "aria-label": "Sleep timer", "aria-pressed": String(!!deadline),
    "aria-expanded": "false", onclick: (e) => openMoreMenu(e.currentTarget, (close) => {
      const set = (seconds, message) => h("button", { type: "button", onclick: act(async () => {
        close();
        await rpc(player, ["sleep", Math.max(0, Math.round(seconds))]);
        toast(message);
        await refreshStatus();
        if ($("#queue")) await loadQueue();
      }) }, message);
      const cur = S.pid === player ? S.status : st;
      const toEnd = Number(cur?.duration) > 0 ? Number(cur.duration) - Number(cur.time || 0) : 0;
      return [h("p", {}, h("b", {}, "Sleep timer"), deadline ? h("small", {}, ` · ${left.textContent} left`) : null),
        ...[15, 30, 45, 60, 90].map((m) => set(m * 60, `Stop in ${m} minutes`)),
        // A book in one file has no chapter end to stop at.
        toEnd > 5 && !(cur?.audiobook?.chapters <= 1) ? set(toEnd + 1, cur?.audiobook ? "Stop at the end of this chapter" : "Stop at the end of this song") : null,
        deadline ? [h("hr"), set(0, "Sleep timer off")] : null];
    }) }, svgIcon("moon"), left);
  const tick = () => {
    const ms = deadline - Date.now();
    if (ms <= 0) {
      deadline = null;
      button.setAttribute("aria-pressed", "false");
      clearInterval(timer);
    }
    left.textContent = ms > 0 ? (ms >= 60_000 ? `${Math.ceil(ms / 60_000)}m` : `${Math.ceil(ms / 1000)}s`) : "";
    button.title = ms > 0 ? `Sleep timer: ${left.textContent} left` : "Sleep timer";
  };
  const timer = deadline ? setInterval(() => button.isConnected ? tick() : clearInterval(timer), 1000) : null;
  if (deadline) tick();
  return button;
}
function moreLikeActions(close, it, player, stamp) {
  const go = (how, label) => h("button", { onclick: act(async () => {
    close();
    if (S.pid !== player) return;
    const r = await rpc(player, ["morelike", `track_id:${it.id}`, `how:${how}`]);
    toast(`Added ${r.added} ${r.added === 1 ? "song" : "songs"} to the queue`);
    if (S.pid === player) await refreshStatus();
  }) }, label);
  const remove = (key, id, name) => h("button", { onclick: act(async () => {
    close();
    if (S.pid !== player) return;
    const { removed } = await rpc(player, ["playlist", "deletegroup", `${key}:${id}`, ...stamp]);
    toast(`Removed ${removed} ${removed === 1 ? "item" : "items"} from the queue`);
    if (S.pid === player) await refreshStatus();
  }) }, `Remove all from ${name}`);
  const artists = it.artist_credits || (it.artist_id && it.artist ? [[it.artist_id, it.artist]] : []);
  const removals = artists.map(([id, name]) => remove("artist_id", id, name));
  if (it.album_id && it.album) removals.push(remove("album_id", it.album_id, it.album));
  return [h("p", {}, "More like ", h("b", {}, it.title)),
    it.artist ? go("artist", `By ${it.artist}`) : null,
    go("similar", "From similar artists"),
    go("genre", "In the same genre"),
    go("era", "From around the same time"),
    removals.length ? [h("hr"), removals] : null];
}
// The programme or podcast a recorded episode belongs to, to go back to it.
function showHref(item) {
  const show = item?.show;
  if (!show?.provider || !show.id) return null;
  return show.provider === APPLE_PODCASTS ? podcastPath(show.id) : `${providerPath(show.provider)}/show:${enc(show.id)}`;
}
// "Artist, Album" under the title, each linking to its page (library items;
// audiobooks go to the book and the author's shelf; episodes to their show).
function nowBy(st, cur) {
  if (!cur) return "";
  const book = !!st.audiobook, local = Number(cur.id) >= 0;
  const link = (text, href) => (text && local && href ? h("a", { href }, text) : text);
  const show = showHref(cur);
  const parts = [
    show && cur.artist ? h("a", { href: show }, cur.artist)
      : link(cur.artist, cur.artist_id ? (book ? `#/books/${cur.artist_id}` : `#/artist/${cur.artist_id}`) : null),
    link(cur.album, cur.album_id ? (book ? `#/book/${cur.album_id}` : `#/album/${cur.album_id}`) : null),
  ].filter(Boolean);
  return parts.flatMap((x, i) => (i ? [", ", x] : [x]));
}
function nudgeLyrics(ms) {
  const cur = S.status?.playlist_loop?.[0];
  if (cur?.song_start_ms) cur.song_start_ms += ms; // early -> the song really started later
  tickLyrics(lyricTime(), true);
  const provider = providerForUrl(cur?.url);
  if (provider) rpc(S.pid, ["radiosync", `provider:${provider.id}`, `adjust:${ms}`]).catch(() => {});
}
let lastLine = -1;
function tickLyrics(t, force) {
  const box = $("#lyrics"); if (!box || box.classList.contains("plain")) return;
  const lines = box.querySelectorAll("p[data-ms]"); if (!lines.length) return;
  const ms = t * 1000; let on = -1;
  lines.forEach((p, i) => { if (Number(p.dataset.ms) <= ms) on = i; });
  if (on === lastLine && !force) return;
  lastLine = on;
  lines.forEach((p, i) => { p.className = i === on ? "on" : i < on ? "past" : ""; });
  if (on >= 0) box.scrollTo({ top: lines[on].offsetTop - box.clientHeight / 2 + lines[on].offsetHeight / 2, behavior: force ? "instant" : "smooth" });
}

// ---------------------------------------------------------------- players & groups
const playerSettingsUrl = (id) => `#/settings/devices/${enc(id)}`;
function batteryText(battery) {
  if (!battery) return null;
  return `Battery ${battery.percent}%${battery.charging ? ", charging" : battery.percent <= 15 ? ", low" : ""}`;
}
function roomNetworkText(network, battery) {
  if (!network) return batteryText(battery) || "";
  const parts = [
    batteryText(battery),
    network.wifi_percent != null ? `Wi-Fi ${network.wifi_percent}%` : null,
    network.rtt_ms != null ? `${network.rtt_ms} ms` : null,
    network.weak ? "Unstable link" : null,
    network.reconnecting ? "Reconnecting" : network.buffering ? "Buffering" : null,
    network.target_ms ? `${fmtMs(network.buffered_ms)} buffered · ${fmtMs(network.target_ms)} target`
      : network.buffer_percent != null ? `Buffer ${network.buffer_percent}%` : null,
    network.throughput_kbps ? `${(network.throughput_kbps / 1000).toFixed(1)} Mbps received` : null,
    network.stream_kbps ? `${network.stream_kbps} kbps audio` : null,
    network.limit_kbps ? `${(network.limit_kbps / 1000).toFixed(2)} Mbps transfer limit` : null,
    network.low_bandwidth_next ? (network.stream_cap_kbps ? `Held to ${network.stream_cap_kbps} kbps` : "Low bandwidth on next track") : null,
  ];
  return parts.filter(Boolean).join(" · ");
}
function roomNetworkStatus(id, data, battery) {
  const status = roomNetworkText(data, battery);
  return h("small", { class: "room-network", "data-room-network": id, hidden: !status }, status);
}
const canEditPlayer = (id) => !!id && (S.admin || S.canSetPlayers !== false && S.me?.role !== "child" && !pstate[id]?.settings_locked);

const devicesOverview = () => ["#/settings/devices", "#/settings/players"].includes(location.hash);

function roomSignature() {
  return JSON.stringify(S.players.map(p => [p.playerid, p.name, p.address, p.model, p.modelname, p.casting, p.power, p.playback_state,
    pstate[p.playerid]?.sync_master, pstate[p.playerid]?.mode, p.current_seq]));
}

async function playersView(remembered) {
  const players = [...S.players];
  const connected = new Set(players.map((p) => p.playerid));
  players.push(...remembered.filter((p) => !connected.has(p.playerid)));
  const selected = S.pid;
  if (mobile?.phoneId && !players.some((p) => mobile.isPhone(p.playerid))) {
    players.push({ playerid: mobile.phoneId, name: "This phone", connected: 0, power: 0, modelname: "Trill Android", dormant: true });
  }
  const [sync, statuses] = await Promise.all([
    api("GET", "/api/sync").catch(() => ({ groups: [] })),
    Promise.all(players.map((p) => p.connected === 0 ? {} : rpc(p.playerid, ["status", "-", 1, "tags:a"]).catch(() => ({})))),
  ]);
  const byId = new Map(players.map((p, index) => [p.playerid, { ...p, st: statuses[index] }]));
  const groups = new Map((sync.groups || []).flatMap((group) => group.members.map((p) => [p.id, group])));
  const syncMaster = id => groups.get(id)?.master || pstate[id]?.sync_master || id;
  const canGroup = (id) => S.admin || !pstate[id]?.settings_locked;
  function roomRow(p, group, syncNumber) {
    const id = p.playerid, active = id === selected, info = p.st || {}, state = pstate[id] || {};
    const name = id === WP.player ? "This browser" : mobile?.isPhone(id) ? "This phone" : p.name;
    const mode = info.mode || state.mode;
    const status = p.dormant ? "Ready to connect" : p.connected === 0 ? "Disconnected"
      : p.playback_state || (!p.power ? "Off" : mode === "play" ? "Playing" : mode === "pause" ? "Paused" : "Idle");
    const source = byId.get(selected);
    const linked = !active && !!selected && syncMaster(id) === syncMaster(selected);
    const canLink = !active && source && p.connected !== 0 && source.connected !== 0
      && p.model !== "webplayer" && source.model !== "webplayer" && canGroup(id)
      && (linked || canGroup(selected) && !state.power_blocked && !pstate[selected]?.power_blocked);
    const song = p.power && (mode === "play" || mode === "pause") ? info.playlist_loop?.[0] : null;
    const volume = h("input", { type: "range", min: 0, max: 100, value: Math.abs(info["mixer volume"] ?? 0), "aria-label": `${name} volume`,
      oninput: (event) => sendVolume(id, Number(event.target.value)),
      onchange: (event) => sendVolume(id, Number(event.target.value), (e) => toast(e.message, true)) });
    const power = nowButton("power", `Turn ${name} ${p.power ? "off" : "on"}`, act(async (event) => {
      const button = event.currentTarget;
      button.disabled = true;
      try {
        await rpc(id, ["power", p.power ? 0 : 1]);
        await refreshPlayers();
        route();
      } finally { button.disabled = false; }
    }), { "aria-pressed": String(!!p.power), disabled: !p.power && !!state.power_blocked });
    if (power.disabled) power.title = state.power_blocked;
    return h("li", { class: `room-row${active ? " current" : linked ? " linked" : ""}${p.connected === 0 && !p.dormant ? " disconnected" : ""}` },
      h("div", { class: "room-name" },
        h("div", {},
          canEditPlayer(id) && (S.admin || !p.settings_locked) && !p.dormant
            ? h("a", { href: playerSettingsUrl(id), title: `Settings for ${name}` }, h("b", {}, name))
            : h("b", {}, name),
          group ? h("span", { class: "room-sync", title: group.members.map(m => m.name).join(" + ") }, svgIcon("link"), `Sync ${syncNumber}`) : null,
          active ? h("span", { class: "room-current" }, "Selected") : null,
          !p.dormant ? h("span", { class: p.casting ? "room-sync" : "room-current" }, p.casting ? "Casting on" : "Casting off") : null),
        song ? h("small", {}, [song.title, song.artist].filter(Boolean).join(" · ")) : null),
      h("div", { class: "room-device" }, deviceDescription(p),
        h("small", {}, p.address || (p.connected === 0 ? (p.last_seen ? `Last seen ${ago(p.last_seen)}` : "") : p.ip?.replace(/:3483$/, "")))),
      h("div", { class: "room-link" }, roomNetworkStatus(id, p.network, p.battery)),
      h("div", { class: "room-status" }, h("span", { class: status === "Playing" ? "playing" : null }, status),
        state.bedtimeUntil != null ? pickerBadge("bed", "Bedtime timer", state.bedtimeUntil, true) : null,
        state.sleepUntil != null ? pickerBadge("moon", "Sleep timer", state.sleepUntil) : null,
        state.profile ? pickerBadge("shield", `Parental controls, ${state.profile}`) : null),
      p.connected !== 0 && !p.local_volume && !info.local_volume ? h("div", { class: "room-volume" }, volume) : null,
      h("div", { class: "room-actions" },
        p.dormant ? h("button", { type: "button", class: "btn quiet", onclick: act(async () => {
          await mobile.streamTo(id);
          choosePlayer(id);
        }) }, "Connect")
          : !active && p.connected !== 0 ? h("button", { type: "button", class: "btn quiet", onclick: () => choosePlayer(id) }, "Select") : null,
        p.connected !== 0 ? power : null,
        group?.master === id && p.connected !== 0 && group.members.every((member) => canGroup(member.id))
          ? h("button", { type: "button", class: "btn quiet", onclick: act(async () => {
              for (const member of group.members) if (member.id !== group.master) await rpc(member.id, ["sync", "-"]);
              await refreshPlayers();
              route();
            }) }, "Ungroup") : null,
        canLink ? nowButton("link", linked ? `Take ${name} out of the group` : `Play ${name} together with ${playerName(selected)}`, act(async () => {
          await rpc(id, ["sync", linked ? "-" : selected]);
          await refreshPlayers();
          route();
        }), { "aria-pressed": String(linked) }) : null));
  }
  // Inserting the selected player first also puts its entire cluster first.
  const ordered = [...byId.values()].sort((a, b) =>
    Number(b.playerid === selected) - Number(a.playerid === selected)
    || Number(a.connected === 0) - Number(b.connected === 0)
    || (a.name || a.playerid).localeCompare(b.name || b.playerid));
  const clusters = new Map();
  for (const player of ordered) {
    const key = syncMaster(player.playerid);
    if (!clusters.has(key)) clusters.set(key, []);
    clusters.get(key).push(player);
  }
  const visible = [], all = [];
  let syncNumber = 0;
  for (const members of clusters.values()) {
    const group = groups.get(members[0].playerid);
    if (group) syncNumber++;
    for (const p of members) {
      const row = roomRow(p, group, syncNumber);
      all.push(row);
      // The household's own players stay listed while they're off. Visitors
      // and old test players drop out after a fortnight.
      if (group || members.length > 1 || p.connected !== 0 || p.dormant || p.customised
        || p.last_seen > Date.now() / 1000 - 14 * 86400) visible.push(row);
    }
  }
  const list = h("ul", { class: "room-list", id: "device-rows" });
  const toggle = h("button", { type: "button", class: "btn quiet offline-toggle", "aria-controls": list.id, onclick: () => {
    S.showOfflinePlayers = !S.showOfflinePlayers;
    renderRows();
  } }, "Show older players");
  const none = empty("No players connected", "Switch on a player or start Trill on another device to connect it.");
  const board = h("div", { class: "rooms" },
    h("div", { class: "head" }, h("h2", {}, "Players"),
      players.length ? h("span", { class: "muted" }, `${players.filter((p) => p.connected !== 0).length} connected`) : null,
      all.length > visible.length ? toggle : null), list);
  function renderRows() {
    const show = !!S.showOfflinePlayers;
    toggle.setAttribute("aria-pressed", String(show));
    const rows = show ? all : visible;
    fill(list, rows.length ? rows : h("li", {}, none));
    updatePickerTimers(board);
  }
  renderRows();
  return board;
}


// OpenSubsonic devices have app credentials and may report playback. They
// never join the list of controllable players or receive room commands.
function subsonicDevices() {
  if (!S.admin && S.me?.role !== "adult") return null;
  const list = h("ul", { class: "room-list" });
  const notice = h("p", { class: "muted", role: "status" }, "Loading devices…");
  const add = S.admin ? h("button", { type: "button", class: "btn small", onclick: act(async () => {
    add.disabled = true;
    try {
      const { people } = await api("GET", "/api/people");
      const listeners = people.filter((p) => p.role === "admin" || p.role === "adult");
      if (!listeners.length) return toast("Add an adult in Security → People first.");
      if (section.isConnected) subsonicDialog({ listeners, server, refresh, watch: (id, status) => {
        pending = { id, status };
      } });
    } finally { add.disabled = false; }
  }) }, "Add device") : null;
  const section = h("section", { class: "rooms sonic-devices" },
    h("div", { class: "head" }, h("h2", {}, "OpenSubsonic"), add), notice, list);
  let server, pending, request = 0, timer;
  const rows = new Map();
  function render(devices) {
    if (pending) {
      const matched = devices.find((d) => d.id === pending.id);
      if (!pending.status.isConnected) pending = null;
      else if (matched?.last_seen) {
        pending.status.textContent = `${matched.client} connected`;
        pending.status.classList.add("confirmed");
        pending = null;
      }
    }
    const ids = new Set(devices.map((d) => d.id));
    for (const [id, row] of rows) if (!ids.has(id)) {
      row.remove();
      rows.delete(id);
    }
    devices.forEach((d, index) => {
      let row = rows.get(d.id);
      if (!row) {
        row = h("li", { class: "sonic-row" }, h("div", { class: "sonic-id" }),
          h("div", { class: "sonic-status" }), S.admin ? h("button", { type: "button", class: "btn quiet small",
            onclick: () => subsonicDialog({ device: row.device, refresh }) }, "Manage") : null);
        rows.set(d.id, row);
      }
      // Preserve focus on Manage as playback advances.
      if (list.children[index] !== row) list.insertBefore(row, list.children[index] || null);
      const old = row.device, playing = d.playback;
      row.device = d;
      if (!old || old.label !== d.label || old.listener !== d.listener || old.client !== d.client || old.address !== d.address ||
          old.playback?.track !== playing?.track) {
        fill(row.firstChild, playing ? h("img", { src: `/music/${playing.track}/cover_100.jpg${coverBust()}`, alt: "", width: 44, height: 44 })
          : h("span", { class: "sonic-icon" }, svgIcon("speaker")),
          h("div", {}, h("b", {}, d.label), h("small", {}, [d.listener, d.client, d.address].filter(Boolean).join(" · "))));
        if (row.lastChild.tagName === "BUTTON") row.lastChild.setAttribute("aria-label", `Manage ${d.label}`);
      }
      const status = $(".sonic-status", row);
      if (playing) {
        const state = { starting: "Starting", playing: "Playing", paused: "Paused" }[playing.state];
        fill(status, h("b", {}, [playing.title, playing.artist].filter(Boolean).join(" — ")),
          h("small", {}, state, playing.duration ? ` · ${fmt(playing.position)} / ${fmt(playing.duration)}` : ""),
          playing.duration ? h("progress", { "aria-label": "Playback position", max: playing.duration, value: playing.position }) : null);
      } else {
        fill(status, d.last_seen ? h("span", { title: new Date(d.last_seen * 1000).toLocaleString() }, `Last seen ${ago(d.last_seen)}`)
          : "No activity recorded yet");
      }
    });
    list.hidden = !devices.length;
    section.hidden = !S.admin && !devices.length;
    const hint = devices.length ? "Playback is controlled in the app. Track details appear when the app reports them."
      : "Connect a Subsonic app to browse, stream and download your music.";
    if (hint !== notice.textContent) notice.textContent = hint;
  }
  async function refresh() {
    clearTimeout(timer);
    const mine = ++request;
    if (!section.isConnected) return;
    try {
      if (document.hidden) return;
      const data = await api("GET", "/api/subsonic/devices");
      if (mine !== request || !section.isConnected) return;
      if (data.error) throw new Error(data.error);
      server = data.server;
      render(data.devices);
    } catch (error) {
      notice.textContent = "Couldn’t update OpenSubsonic devices. Retrying…";
    } finally {
      if (mine === request && section.isConnected) timer = setTimeout(refresh, 5000);
    }
  }
  timer = setTimeout(refresh, 0);
  return section;
}

function subsonicDialog({ device, listeners, server, refresh, watch }) {
  const path = (id) => `/api/people/${id}/subsonic`;
  const editPath = device && `${path(device.user)}/${device.id}`;
  const field = (title, input) => h("label", { class: "person-field" }, h("span", {}, title), input);
  const label = h("input", { class: "inp", required: true, maxlength: 48, value: device?.label || "",
    placeholder: "e.g. Kitchen tablet", autocomplete: "off" });
  const listener = device ? null : h("select", { class: "inp" }, listeners.map((u) =>
    h("option", { value: u.id, selected: u.id === S.me?.id }, u.name)));
  const heading = h("h2", { id: "sonic-heading" }, device ? "Manage device" : "Add OpenSubsonic device");
  const error = h("p", { role: "alert", class: "person-error" });
  const cancel = h("button", { type: "button", class: "btn quiet", onclick: () => dialog.close() }, "Cancel");
  const save = h("button", { class: "btn", type: "submit" }, device ? "Save name" : "Create credentials");
  const revoke = device ? h("button", { type: "button", class: "btn danger", onclick: async () => {
    if (await ask(`Revoke access for ${device.label}? This app will need new credentials to connect again.`)) submit("DELETE");
  } }, "Revoke access") : null;
  const body = h("div", { class: "dlg-body" }, field("Device name", label),
    listener ? field("Listener", listener) : null,
    h("small", { class: "muted" }, device ? `Connected to ${device.listener}’s music. Renaming keeps the same credentials.`
      : "Use a separate login for each device. The app can stream and download the listener’s music."));
  const foot = h("div", { class: "dlg-foot" }, error, revoke, cancel, save);
  const form = h("form", { onsubmit: (e) => { e.preventDefault(); submit(device ? "PUT" : "POST"); } }, body, foot);
  const dialog = h("dialog", { class: "dlg sonic-dialog", "aria-labelledby": "sonic-heading" },
    h("div", { class: "dlg-head" }, heading), form);
  dialog.addEventListener("cancel", (e) => { if (save.disabled && save.isConnected) e.preventDefault(); });
  dialog.addEventListener("close", () => dialog.remove(), { once: true });
  showDialog(dialog);
  label.focus();
  label.select();

  async function submit(method) {
    if (save.disabled) return;
    const name = label.value.trim();
    if (method !== "DELETE" && !name) { error.textContent = "Enter a device name."; label.focus(); return; }
    for (const el of form.elements) el.disabled = true;
    try {
      const result = await api(method, editPath || path(listener.value), method === "DELETE" ? undefined : { label: name });
      if (result.error) throw new Error(result.error);
      refresh();
      if (device) {
        dialog.close();
        toast(method === "DELETE" ? "Access revoked" : "Device renamed");
      } else {
        heading.textContent = `Connect ${name}`;
        const origin = !mobile && !["localhost", "127.0.0.1", "[::1]"].includes(location.hostname) ? location.origin : server;
        fill(body, ...subsonicCredentials(result, origin));
        const done = h("button", { class: "btn", type: "button", onclick: () => dialog.close() }, "Done");
        const status = h("small", { class: "muted", role: "status" }, "Waiting for the app to connect…");
        fill(foot, status, done);
        watch(result.id, status);
        done.focus();
      }
    } catch (e) {
      error.textContent = e.message;
      for (const el of form.elements) el.disabled = false;
    }
  }
}

function subsonicCredentials(result, origin) {
  const message = h("small", { role: "status", class: "muted" });
  function copyField(title, value) {
    const input = h("input", { class: "inp", "aria-label": title, readonly: true, autocomplete: "off",
      spellcheck: "false", value, onclick: () => input.select() });
    const copy = h("button", { type: "button", class: "btn quiet small", "aria-label": `Copy ${title}`, onclick: async () => {
      try {
        if (navigator.clipboard?.writeText) await navigator.clipboard.writeText(value);
        else {
          // Local HTTP has no Clipboard API. Keep manual selection as a fallback.
          input.focus(); input.select();
          if (!document.execCommand("copy")) throw new Error();
        }
        message.textContent = `${title} copied`;
      } catch {
        input.focus(); input.select();
        message.textContent = "Selected. Use your device’s Copy command.";
      }
    } }, "Copy");
    return h("div", { class: "sonic-value" }, h("small", {}, title), input, copy);
  }
  const fields = h("div", { class: "sonic-fields" });
  const method = h("div", { class: "seg", role: "group", "aria-label": "Sign-in method" },
    ["Username and password", "API key"].map((title, i) => h("button", { type: "button", onclick: () => select(i) }, title)));
  function select(index) {
    Array.from(method.children).forEach((button, i) => button.setAttribute("aria-pressed", String(i === index)));
    fill(fields, index ? copyField("API key", result.apiKey)
      : [copyField("Username", result.username), copyField("App password", result.password)]);
    message.textContent = "";
  }
  select(0);
  return [h("div", {}, "Choose Subsonic or OpenSubsonic in the app. Save these details before closing. They’re shown only once."),
    origin ? copyField("Server address", origin) : h("small", {}, "Use Trill’s network address and port as the server."),
    method, fields, message];
}
async function songboardsView(players) {
  const result = await api("GET", "/api/songboards").catch((error) => ({ error: error.message }));
  const serialProblem = !window.isSecureContext ? "Open Trill over HTTPS, or at localhost on this computer, to set up a Songboard over USB."
    : !("serial" in navigator && "showDirectoryPicker" in window) ? "Setting up a Songboard over USB needs Chrome or Edge on a computer." : null;
  const setUp = h("button", { class: "btn quiet", type: "button", disabled: !!serialProblem, title: serialProblem || "",
    onclick: act(async () => {
      const { openSongboardInstaller } = await import("/ui/songboard-install.js");
      openSongboardInstaller({ players: activePlayers().map(p => ({ ...p, name: playerOption(p) })), api, webFetch, done: route });
    }) }, "Set up a Songboard");
  // Trill learns of new Songboard releases nightly, or when asked here.
  const release = result.release;
  const checkUpdates = h("button", { class: "btn quiet", type: "button", onclick: act(async () => {
    checkUpdates.disabled = true;
    try {
      const r = await api("POST", "/api/songboards/release");
      if (r.error) throw new Error(r.error);
      toast(r.release?.tag === release?.tag ? `Songboard ${r.release.tag} is the latest` : `Found Songboard ${r.release.tag}`);
      await route();
    } finally { checkUpdates.disabled = false; }
  }) }, "Check for updates");
  const section = h("section", { class: "rooms songboards" },
    h("div", { class: "head" }, h("h2", {}, "Songboards"),
      result.error ? null : h("small", { class: "muted" }, release
        ? `Latest release ${release.tag}, checked ${new Date(release.checked * 1000).toLocaleString([], { dateStyle: "medium", timeStyle: "short" })}`
        : "No release checked yet"),
      setUp, result.error ? null : checkUpdates));
  if (result.error) {
    section.append(h("p", { role: "status" }, result.error));
    return section;
  }

  // Players that are on now, plus whichever one a board already follows.
  const connected = new Set(S.players.filter((p) => p.connected !== 0).map((p) => p.playerid));
  function activePlayers(keep) {
    return players.filter((p) => connected.has(p.playerid) || p.playerid === keep)
      .sort((a, b) => (a.name || "").localeCompare(b.name || ""));
  }
  const playerOptions = (selected, placeholder) => [
    placeholder ? h("option", { value: "", selected: !selected }, placeholder) : null,
    ...activePlayers(selected).map((p) => h("option", { value: p.playerid, selected: selected === p.playerid },
      playerOption(p) + (connected.has(p.playerid) ? "" : " (off)"))),
  ];
  const check = (result) => {
    if (result.error) throw new Error(result.error);
  };

  const list = h("ul", { class: "room-list songboard-list" });
  for (const board of result.boards) {
    const path = `/api/songboards/${enc(board.ref)}`;
    const linked = board.player_name || players.find((p) => p.playerid === board.player)?.name || board.player;
    const changing = board.status === "pending" || board.status === "applying";
    const availability = changing ? "Updating" : board.waiting ? "Waiting to connect" : !board.online ? "Offline"
      : board.status === "rolled_back" ? "Update rolled back" : "Online";
    const row = h("li", { class: `songboard-row${board.online ? "" : " disconnected"}` });
    const feedback = h("small", { class: "muted", role: "status" });
    const busy = (on) => row.querySelectorAll("button, select").forEach((el) => { el.disabled = on; });
    const run = (status, success, work) => act(async () => {
      busy(true);
      feedback.textContent = status;
      try {
        check(await work());
        toast(success);
        await route();
      } finally {
        busy(false);
        feedback.textContent = "";
      }
    });
    const follows = board.online && board.reported_player && !changing
      ? h("select", { class: "songboard-player", "aria-label": `Player ${board.name} follows`,
        onchange: (event) => {
          const player = event.currentTarget.value;
          run("Switching player…", "Songboard now follows " + (players.find((p) => p.playerid === player)?.name || "that player"),
            () => api("POST", `${path}/player`, { player }))();
        } }, playerOptions(board.player))
      : h("span", {}, linked || "No player");
    const button = (label, onclick, extra = "") => h("button", { class: `btn quiet small${extra}`, type: "button", onclick }, label);
    row.append(
      h("div", { class: "room-name" }, h("b", {}, board.name),
        h("small", {}, [board.address, Array.isArray(board.micropython) ? `MicroPython ${board.micropython.join(".")}` : null].filter(Boolean).join(" · "))),
      h("div", { class: "songboard-follow" }, h("small", { class: "muted" }, "Follows"), follows),
      h("div", { class: "room-status" }, h("span", { class: availability === "Online" ? "playing" : null }, availability), feedback),
      h("div", { class: "room-actions" },
        board.update && !changing ? button("Update", run("Updating and waiting for the board to confirm…", "Songboard updated",
          () => api("POST", `${path}/update`)), " accent") : null,
        board.online && !changing ? button("Restart", run("Restarting…", "Songboard restarting", () => api("POST", `${path}/reboot`))) : null,
        button("Forget", async () => {
          if (await ask(`Forget ${board.name}?`)) run("Removing…", "Songboard removed", () => api("DELETE", path))();
        })));
    list.append(row);
  }
  if (!result.boards.length) list.append(h("li", {}, empty("No Songboards yet",
    serialProblem || "Plug a Songboard into this computer over USB and choose Set up a Songboard.")));
  section.append(list);

  const name = h("input", { required: true, maxlength: 80, autocomplete: "off", placeholder: "Kitchen Songboard" });
  const address = h("input", { required: true, inputmode: "decimal", autocomplete: "off", placeholder: "192.168.1.40" });
  const key = h("input", { required: true, type: "password", autocomplete: "new-password" });
  const player = h("select", {}, playerOptions(null, "As set on the board"));
  const submit = h("button", { class: "btn small", type: "submit" }, "Add");
  section.append(h("details", { class: "songboard-add" }, h("summary", {}, "Add a board set up from the command line"),
    h("form", { class: "songboard-add-form", onsubmit: act(async (event) => {
      event.preventDefault();
      submit.disabled = true;
      try {
        check(await api("POST", "/api/songboards", {
          name: name.value, address: address.value.trim(), key: key.value.trim(), player: player.value || null,
        }));
        toast("Songboard added");
        await route();
      } finally { submit.disabled = false; }
    }) },
    h("label", {}, h("span", {}, "Name"), name),
    h("label", {}, h("span", {}, "IP address"), address),
    h("label", {}, h("span", {}, "OTA key"), key),
    h("label", {}, h("span", {}, "Player"), player),
    submit)));
  return section;
}

// ---------------------------------------------------------------- player settings
// The time axis uses the server's monotonic clock. Request only new points
// after the first window, and stop renewing the faster sampling when hidden.
function playerDiagnostics(id) {
  const details = h("div", { class: "diag-details" }, "Reading player status…");
  const canvas = h("canvas", { role: "img", "aria-label": "Latency, throughput and buffer fill over time" });
  const note = h("small", { class: "muted" });
  const period = h("select", { "aria-label": "Graph duration", onchange: draw },
    [1, 5, 10].map(m => h("option", { value: m }, m + " min")));
  const panel = h("section", { class: "card diagnostics" },
    h("div", { class: "diag-head" }, h("h2", {}, "Playback diagnostics"), period), details, canvas, note);
  let samples = [], now = 0, cursor = null, synced = false;
  const rate = v => v >= 1000 ? (v / 1000).toFixed(2) + " Mbps" : v + " kbps";
  const metrics = [
    ["Latency", v => v + " ms", "--ink", 10],
    ["Throughput", rate, "--success", 100],
    ["Buffer", v => v + "%", "--warning", 100],
    ["Sync drift", v => (v > 0 ? "+" : "") + v + " ms", "--danger", 10, true],
  ];
  function draw() {
    const w = canvas.clientWidth, scale = window.devicePixelRatio || 1;
    if (!w) return;
    const series = synced ? metrics : metrics.slice(0, 3);
    const height = series.length * 66 + 20;
    canvas.style.height = height + "px";
    canvas.setAttribute("aria-label", series.map(([name]) => name).join(", ") + " over time");
    canvas.width = w * scale;
    canvas.height = height * scale;
    const ctx = canvas.getContext("2d"), style = getComputedStyle(panel);
    ctx.scale(scale, scale);
    ctx.font = `500 14px ${style.fontFamily}`;
    const duration = Number(period.value) * 60000;
    const points = samples.filter(s => s[0] >= now - duration);
    const x = t => 1 + (w - 2) * (1 - (now - t) / duration);
    const selected = cursor == null ? points.at(-1) : points.reduce((best, s) =>
      !best || Math.abs(x(s[0]) - cursor) < Math.abs(x(best[0]) - cursor) ? s : best, null);
    const reading = selected && (cursor != null || now - selected[0] < 6500) ? selected : null;
    ctx.fillStyle = style.color;
    for (let i = 0; i <= 4; i++) {
      const pos = i * (w - 1) / 4;
      ctx.globalAlpha = .1;
      ctx.fillRect(pos, 20, 1, height - 42);
      ctx.globalAlpha = 1;
      ctx.textAlign = i === 0 ? "left" : i === 4 ? "right" : "center";
      ctx.fillText(i === 4 ? "Now" : "−" + fmt((4 - i) * duration / 4000), pos, height - 4);
    }
    series.forEach(([label, format, color, minimum, signed], index) => {
      const k = index + 1, top = index * 66;
      const maximum = Math.max(minimum, ...points.map(s => Math.abs(s[k] ?? 0)));
      const y = v => top + (signed ? 42 - 20 * v / maximum : 62 - 40 * v / maximum);
      ctx.fillStyle = ctx.strokeStyle = style.getPropertyValue(color).trim();
      ctx.textAlign = "left";
      ctx.fillText(label + "   " + (reading?.[k] == null ? "—" : format(reading[k])), 0, top + 14);
      ctx.textAlign = "right";
      ctx.fillText(signed ? "±" + maximum + " ms" : "0 – " + format(maximum), w, top + 14);
      ctx.globalAlpha = .15;
      ctx.fillRect(0, y(0), w, 1);
      ctx.globalAlpha = 1;
      ctx.lineWidth = 1.8;
      ctx.beginPath();
      let last;
      for (const s of points) {
        if (s[k] == null) { last = null; continue; }
        const px = x(s[0]), py = y(s[k]);
        if (last && s[0] - last <= 6500) ctx.lineTo(px, py);
        else { ctx.moveTo(px, py); ctx.fillRect(px - 1, py - 1, 2, 2); }
        last = s[0];
      }
      ctx.stroke();
      if (reading?.[k] != null) {
        ctx.beginPath();
        ctx.arc(x(reading[0]), y(reading[k]), 3, 0, Math.PI * 2);
        ctx.fill();
      }
    });
    if (cursor != null && selected) {
      ctx.fillStyle = style.color;
      ctx.globalAlpha = .45;
      ctx.fillRect(x(selected[0]), 18, 1, height - 40);
    }
    note.textContent = (cursor != null && selected ? fmtMs(now - selected[0]) + " ago · " : "") +
      (points.some(s => s.slice(1).some(v => v != null))
        ? (synced ? "Positive drift means ahead, negative means behind. The reference shows its offset from the furthest player. " : "") +
          "Gaps indicate missing readings."
        : "Waiting for player readings. Some players don’t report these metrics.");
  }
  canvas.onpointermove = e => { cursor = e.offsetX; draw(); };
  canvas.onpointerleave = () => { cursor = null; draw(); };
  function render(d) {
    const n = d.network || {}, sr = d.stream;
    const codec = sr && [sr.input !== sr.codec && sr.input, sr.codec].filter(Boolean).join(" → ");
    const conversion = !sr ? null : sr.how === "internet" && sr.why ? "Checking AAC compatibility"
      : ["direct", "internet"].includes(sr.how) ? "Direct play · No transcoding"
      : (sr.codec === "PCM" ? "Decoded to PCM" : "Transcoded") +
        (sr.why ? " because " + sr.why : " for player compatibility");
    const buffer = n.target_ms ? fmtMs(n.buffered_ms) + " of " + fmtMs(n.target_ms) + " target"
      : n.buffered_ms != null ? fmtMs(n.buffered_ms) + " buffered"
      : d.output_percent != null ? d.output_percent + "% output buffer"
      : n.buffer_percent != null ? n.buffer_percent + "% stream buffer" : null;
    fill(details,
      h("div", {}, [d.address, d.uptime_s != null ? "Player uptime " + fmt(d.uptime_s) : "Connected for " + fmt(d.connected_s)].filter(Boolean).join(" · ")),
      h("div", {}, h("strong", {}, [d.state, codec].filter(Boolean).join(" · ")),
        buffer ? " · " + buffer : "", n.buffering && d.state !== "Buffering" ? " · Buffering" : ""),
      conversion ? h("div", { class: "muted" }, conversion) : null);
  }
  async function poll() {
    if (!panel.isConnected) return;
    // Scrolled out of sight, it waits: the player keeps the history.
    const { top, bottom } = panel.getBoundingClientRect(), seen = bottom > 0 && top < innerHeight;
    if (!document.hidden && (seen || !samples.length)) {
      try {
        const d = await api("GET", `/api/players/${enc(id)}/diagnostics?since=${samples.at(-1)?.[0] || 0}`);
        if (!panel.isConnected) return;
        if (d.now == null) {
          details.textContent = d.state || d.error || "Diagnostics unavailable";
          canvas.hidden = period.hidden = true;
          note.textContent = "";
          samples = [];
        } else {
          canvas.hidden = period.hidden = false;
          if (d.now < now) samples = [];
          now = d.now;
          synced = !!d.synced;
          samples = samples.concat(d.samples).filter(s => s[0] >= now - 600000);
          render(d);
          draw();
        }
      } catch (error) {
        details.textContent = "Couldn’t refresh diagnostics. Retrying…";
        note.textContent = "";
        canvas.hidden = true;
      }
    }
    if (panel.isConnected) setTimeout(poll, 1000);
  }
  requestAnimationFrame(poll);
  return panel;
}

async function playerView(id) {
  if (!canEditPlayer(id)) return empty("Player settings are locked", "An admin can change this player’s settings.");
  const prefsUrl = `/api/players/${enc(id)}/prefs`;
  const house = S.admin ? await api("GET", "/api/state") : null;
  const pr = house?.prefs?.[id] || await api("GET", prefsUrl);
  if (pr.error) throw new Error(pr.error);
  const p = S.players.find((x) => x.playerid === id) || house?.players?.find((x) => x.id === id) || {};
  const network = p.network;
  const name = p.name || pr.name || id;
  const offline = !p.connected;
  const st = offline ? {} : await rpc(id, ["status", "-", 1]).catch(() => ({}));
  const save = (patch, msg = "Saved") => act(async () => {
    const result = await api("PUT", prefsUrl, patch);
    if (result.error) throw new Error(result.error);
    toast(msg);
  })();
  return h("div", {},
    h("div", { class: "head player-heading" }, h("h2", {}, name),
      S.admin ? h("a", { href: `#/settings/activity/${enc(id)}` }, "Activity") : null,
      h("a", { href: "#/settings/devices" }, "All devices")),
    offline ? null : playerDiagnostics(id),
    h("section", { class: "card" }, h("p", {}, [offline ? (pr.last_seen ? `Disconnected, last seen ${ago(pr.last_seen)}` : "Disconnected") : null, p.modelname || p.model || pr.modelname, p.firmware ? `firmware ${p.firmware}` : null].filter(Boolean).join(", ")),
      h("label", { class: "field" }, h("span", {}, "Name", pr.locked ? h("small", {}, "Locked by parental rules: only an admin can change it.") : null), h("input", { type: "text", value: name, onchange: (e) => act(async () => { if (offline) { await save({ name: e.target.value }, "Renamed"); route(); }
        else { await rpc(id, ["name", e.target.value]); toast("Renamed"); refreshPlayers(); } })() })),
      S.admin ? h("div", { class: "field" },
        h("span", {}, "Enable casting", h("small", {}, "Anyone on your network can play audio here using AirPlay or AriaCast, even if this player is a Chromecast device. Every player in a group must opt in. Bedtime stories, parental controls and baby mode block casting.")),
        h("label", { class: "switch" }, h("input", { type: "checkbox", "aria-label": "Enable casting", checked: pr.casting, onchange: act(async (event) => {
          const toggle = event.target;
          toggle.disabled = true;
          try {
            const result = await api("PUT", prefsUrl, { casting: toggle.checked });
            if (!result.ok) throw new Error(result.error || "Couldn’t save casting preference");
            await refreshPlayers();
            toast("Saved");
          } catch (error) {
            toggle.checked = !toggle.checked;
            throw error;
          } finally { toggle.disabled = false; }
        }) }), "On")) : null,
      offline ? null : h("div", { class: "field" }, h("span", {}, "Power"), h("label", { class: "switch" }, h("input", { type: "checkbox", checked: st.power ? true : null, onchange: (e) => act(async () => { await rpc(id, ["power", e.target.checked ? 1 : 0]); })() }), "On")),
      h("label", { class: "field" }, h("span", {}, "Sync delay", h("small", {}, "Milliseconds this player's speakers lag, e.g. Bluetooth.")), h("input", { type: "number", value: pr.sync_delay_ms ?? 0, step: 10, onchange: (e) => save({ sync_delay_ms: Number(e.target.value) }) })),
      h("label", { class: "field" }, h("span", {}, "Volume levelling"), h("select", { onchange: (e) => save({ replay_gain: Number(e.target.value) }) }, ["Off", "Per track", "Per album", "Smart"].map((n, i) => h("option", { value: i, selected: (pr.replay_gain ?? 3) === i ? true : null }, n)))),
      h("label", { class: "field" }, h("span", {}, "Crossfade"), h("select", { onchange: (e) => save({ crossfade_secs: Number(e.target.value) }) }, [0, 2, 4, 6, 8, 10].map((s) => h("option", { value: s, selected: (pr.crossfade_secs ?? 0) === s ? true : null }, s ? `${s} seconds` : "Off")))),
      h("label", { class: "field" }, h("span", {}, "Announcement volume", h("small", {}, "Turns the player up for a message or sound, then back. It never turns it down, or past a parental limit.")),
        h("select", { onchange: (e) => save({ announce_volume: Number(e.target.value) }) }, [...new Set([0, 1, 20, 30, 40, 50, 60, 70, 80, 90, 100, pr.announce_volume || 0])].sort((a, b) => a - b).map((v) =>
          h("option", { value: v, selected: (pr.announce_volume || 0) === v ? true : null }, v > 1 ? `At least ${v}%` : v ? "Same as the player" : "Louder than the player")))),
      h("div", { class: "field" }, h("span", {}, "When the queue ends"), h("label", { class: "switch" }, h("input", { type: "checkbox", checked: pr.dstm ? true : null, onchange: (e) => save({ dstm: e.target.checked }) }), "Keep playing similar music")),
      offline ? null : h("label", { class: "field" }, h("span", {}, "Sleep timer"), h("select", { onchange: (e) => act(async () => { await rpc(id, ["sleep", e.target.value]); toast(e.target.value > 0 ? "Sleep timer set" : "Sleep timer off"); })() }, [0, 15, 30, 45, 60, 90].map((m) => h("option", { value: m * 60 }, m ? `In ${m} minutes` : "Off"))))),
    network?.native || network?.can_lower_bandwidth ? h("section", { class: "card" },
      h("h2", {}, "Network playback"),
      roomNetworkStatus(id, network, S.players.find((p) => p.playerid === id)?.battery),
      h("label", { class: "field" }, h("span", {}, network.native ? "Adaptive buffering" : "Bandwidth",
        h("small", {}, network.native ? "Build up a reserve for solo playback when the connection is unreliable."
          : "If the player runs out of audio, Trill restarts it on a smaller stream, about half the size each time, and steps back up after 15 quiet minutes.")),
        h("select", { onchange: (e) => save({ network_mode: Number(e.target.value) }) },
          (network.native ? ["Off", "Automatic"] : ["Off", "Automatic", "Low bandwidth"]).map((label, i) =>
            h("option", { value: i, selected: (pr.network_mode ?? 1) === i }, label)))),
      network.native ? h("label", { class: "field" }, h("span", {}, "Maximum buffer",
        h("small", {}, "Applies to music, books and podcast episodes. Sync groups and live radio use a shorter buffer.")),
        h("select", { onchange: (e) => save({ network_buffer_secs: Number(e.target.value) }) },
          [15, 30, 60, 120, 300].map((seconds) => h("option",
            { value: seconds, selected: (pr.network_buffer_secs ?? 300) === seconds }, `${seconds >= 60 ? seconds / 60 : seconds} ${seconds === 60 ? "minute" : seconds > 60 ? "minutes" : "seconds"}`)))) : null) : null,
    h("section", { class: "card" }, h("h2", {}, "Sound"), h("p", {}, "For listening to voices, e.g. audiobooks at night. Changes apply straight away."),
      h("label", { class: "field" }, h("span", {}, "Soften voices", h("small", {}, "Takes the edge off harsh or hissy speech, without muffling it.")),
        h("select", { onchange: (e) => save({ soften: Number(e.target.value) }) }, ["Off", "A little", "More", "Most"].map((n, i) => h("option", { value: i, selected: (pr.soften ?? 0) === i ? true : null }, n)))),
      h("label", { class: "field" }, h("span", {}, "Even out the volume", h("small", {}, "Quiet passages louder, loud ones quieter, so you can listen low.")),
        h("select", { onchange: (e) => save({ even_out: Number(e.target.value) }) }, ["Off", "Gently", "Strongly"].map((n, i) => h("option", { value: i, selected: Number(pr.even_out ?? 0) === i ? true : null }, n)))),
      (() => {
        const out = h("output", {}), bal = Number(pr.balance ?? 0);
        const say = (v) => (out.textContent = v === 0 ? "Centre" : v < 0 ? `Right side ${v <= -100 ? "silent" : `at ${100 + v}%`}` : `Left side ${v >= 100 ? "silent" : `at ${100 - v}%`}`);
        say(bal);
        return h("div", { class: "field" }, h("span", {}, "Balance", h("small", {}, "Turn one side down, e.g. so one side of the bed stays quiet.")),
          h("div", { class: "balance" }, h("small", {}, "L"),
            h("input", { type: "range", min: -100, max: 100, step: 10, value: bal, "aria-label": "Balance", oninput: (e) => say(Number(e.target.value)), onchange: (e) => save({ balance: Number(e.target.value) }) }),
            h("small", {}, "R"), out));
      })(),
      h("label", { class: "field" }, h("span", {}, "Use for"), h("select", { onchange: (e) => save({ sound_all: e.target.value === "1" }) },
        h("option", { value: "0", selected: pr.sound_all ? null : true }, "Audiobooks only"), h("option", { value: "1", selected: pr.sound_all ? true : null }, "Everything")))),
    house ? h("section", { class: "card rules" }, h("h2", {}, "Parental rules"), h("p", {}, "Rules are enforced by the server for this player, whichever app controls it."),
      (house.people || []).length ? h("label", { class: "field" }, h("span", {}, "Usually listened to by", h("small", {}, "Their audiobook places and podcasts are used when someone plays from this player itself or an app.")),
        h("select", { onchange: (e) => save({ assumed_user: Number(e.target.value) || 0 }, "Saved") },
          h("option", { value: "0" }, "Whoever last played here"),
          house.people.map((u) => h("option", { value: u.id, selected: pr.assumed_user === u.id ? true : null }, u.name)))) : null,
      h("label", { class: "field" }, h("span", {}, "Rule set"), h("select", { onchange: (e) => save({ profile: e.target.value || null }, e.target.value ? `Applied ${e.target.value}` : "Rules removed") }, h("option", { value: "" }, "No restrictions"), Object.keys(house.profiles).map((n) => h("option", { value: n, selected: pr.profile === n ? true : null }, n)))),
      h("div", { class: "field" }, h("span", {}, "Listened today"), h("span", {}, `${(offline ? pr : house.players.find((x) => x.id === id))?.listened_today_min ?? 0} minutes`)),
      stopTimer(pr, id),
      h("div", { class: "field" }, h("span", {}), h("a", { href: "#/settings/parental" }, "Edit rule sets in Settings"))) : null,
    house ? h("section", { class: "card" }, h("h2", {}, "Remove this player"), h("p", {}, "Blocking disconnects it and stops it joining again until you unblock it in Settings, Security."),
      h("button", { class: "btn danger", onclick: act(async () => { if (!await ask(`Block ${name}?`)) return; const r = await api("POST", `/api/players/${enc(id)}/block`); if (r.error) throw new Error(r.error); toast(`${name} blocked`); location.hash = "#/settings/devices"; }) }, "Block this player"),
      offline ? [h("p", { style: "margin-top:16px" }, "Forgetting it clears its settings and queue and takes it off the list. If it connects again it starts afresh."),
        h("button", { class: "btn danger", onclick: act(async () => {
          if (!await ask(`Forget ${name} and its settings?`)) return;
          await rpc(id, ["client", "forget"]);
          toast(`${name} forgotten`);
          location.hash = "#/settings/devices";
        }) }, "Forget this player")] : null) : null);
}

// ---------------------------------------------------------------- settings
// Read-only view of settings that live in the config file.
function configCard(house, title, intro, rows, section) {
  const c = house.config, file = house.config_file;
  const where = file ? `Set${section ? ` in [${section}]` : ""} in ${file}. Edit it and restart the server to change them.` : "Built-in defaults. Start the server with --config <file> to get a documented file you can edit.";
  return h("section", { class: "card" }, h("h2", {}, title), intro ? h("p", {}, intro) : null,
    h("dl", { class: "conf" }, rows.flatMap(([k, f]) => [h("dt", {}, k), h("dd", {}, String(f(c) ?? ""))])),
    h("p", { class: "muted", style: "margin-top:12px" }, where),
    (house.config_warnings || []).length && !section ? h("div", { class: "card rules", style: "margin-top:12px" }, h("h2", {}, "Problems in the config file"), h("ul", {}, house.config_warnings.map((w) => h("li", {}, w)))) : null);
}
const SETTINGS_TABS = [["preferences", "Preferences"], ["devices", "Devices"], ["library", "Library"], ["announcements", "Announcements"], ["agent", "Agent"], ["plugins", "Plugins"], ["security", "Security"], ["activity", "Activity"]];
// Library's own pages, shown as a second row of tabs.
const LIBRARY_TABS = [["library", "Overview"]];
async function settingsView(tab, player) {
  if (tab === "casting") tab = "devices";
  if (S.admin && ["medic","issues","intake","genres","artwork"].includes(tab)) {
    const kind = { genres: "missing_genres", artwork: "missing_covers", intake: "import" }[tab] || "";
    history.replaceState(history.state, "", "#/medic" + (kind ? "/" + kind : ""));
    lastHash = location.hash;
    setSection("medic");
    return medicView(kind);
  }
  // Everyone has Preferences; other people only see a player's own page
  // (from the players list), and admins see the household settings too.
  if (!S.admin && tab !== "devices") tab = "preferences";
  else if (!SETTINGS_TABS.some(([id]) => id === tab) && !["parental", "people", "intake", "issues"].includes(tab)) tab = "preferences";
  const libraryPage = LIBRARY_TABS.some(([id]) => id === tab) ? tab : tab === "intake" ? "issues" : null;
  const house = ["preferences", "devices", "announcements", "agent", "plugins", "activity"].includes(tab) ? null : await api("GET", "/api/state");
  let body;
  if (tab === "preferences") body = await preferencesView(player);
  else if (tab === "devices") {
    if (player) body = await playerView(player);
    else {
      const remembered = await rememberPlayers();
      const known = new Map([...remembered, ...S.players].map((p) => [p.playerid, p]));
      // Songboards are asked over the network, so the players don't wait for
      // them: the section fills in when they answer, and a redraw keeps the
      // last one showing until then.
      let boards = null;
      if (S.admin) {
        boards = h("div", {}, S.songboardsSection);
        const ask = S.songboardsAsk = (S.songboardsAsk || 0) + 1;
        songboardsView([...known.values()]).then((section) => {
          if (ask !== S.songboardsAsk) return;
          S.songboardsSection = section;
          fill(boards, section);
        }, () => {});
      }
      const discovery = S.admin ? await discoveryCard().catch(() => h("p", { class: "muted" }, "Couldn’t load discovery settings.")) : null;
      body = h("div", {}, await playersView(remembered), subsonicDevices(), discovery, boards);
    }
  }
  else if (tab === "parental") body = parentalTab(house);
  else if (tab === "security" || tab === "people") {
    // People and parental rule sets live under Security.
    body = h("div", {}, await peopleTab(house), parentalTab(house), securityTab(house));
    if (player === "scrobbling") requestAnimationFrame(() => $("#security-scrobbling", body)?.scrollIntoView({ block: "start" }));
    tab = "security";
  }
  else if (tab === "announcements") body = await announceSettingsCard();
  else if (tab === "agent") body = await agentSettingsCard();
  else if (tab === "plugins") body = await pluginsView();
  else if (tab === "activity") body = await activityView(player);
  else body = await libraryTab(house);
  return h("div", {},
    h("div", { class: "head" }, h("h1", {}, "Settings"),
      h("div", { class: "seg settings-tabs" },
        S.admin ? h("div", { class: "seg", role: "tablist" }, SETTINGS_TABS.map(([k, l]) => h("button", { role: "tab", "aria-pressed": String(k === (libraryPage ? "library" : tab)), onclick: () => (location.hash = `#/settings/${k}`) }, l))) : null,
        h("a", { class: "issue-link", href: "https://github.com/TrillPlayer/trill/issues/new", target: "_blank", rel: "noopener", title: "Opens GitHub in a new tab" }, "Report an issue", h("span", { "aria-hidden": "true" }, " ↗")))),
    libraryPage && LIBRARY_TABS.length > 1 ? h("nav", { class: "seg subtabs", "aria-label": "Library" }, LIBRARY_TABS.map(([k, l]) =>
      h("a", { href: `#/settings/${k}`, "aria-current": k === libraryPage ? "page" : null }, l))) : null,
    body);
}

// ---------------------------------------------------------------- preferences
// Each person's own settings, kept on the server so they follow them from
// device to device (see src/prefs.rs). Signed out, there's nobody to keep
// them for.
async function loadPrefs() {
  if (!S.me) S.prefs = null;
  else {
    const res = await webFetch("/api/me/prefs", { cache: "no-store" }).catch(() => null);
    // A signed-in person's preferences stay put if the server can't be asked
    // just now; only an answer from the server replaces them.
    if (res?.ok) S.prefs = (await res.json().catch(() => null))?.prefs || null;
    else if (res && (res.status === 401 || res.status === 403)) S.prefs = null;
  }
  applyTheme();
}
function applyTheme() {
  const theme = S.prefs?.theme ?? store.get("theme") ?? "auto";
  store.set("theme", theme);
  const shown = bedtimeMode.on ? "dark" : theme;
  if (shown === "auto") delete document.documentElement.dataset.theme;
  else document.documentElement.dataset.theme = shown;
  syncBars();
}
applyTheme();
if (bedtimeMode.on) showBedtime();
async function savePrefs(change, message = "Saved") {
  const r = await api("PUT", "/api/me/prefs", change);
  if (!r.ok) throw new Error(r.error || "Couldn't save that");
  S.prefs = r.prefs;
  applyTheme();
  toast(message);
}
function playChoices(anchor, title, choices) {
  openMoreMenu(anchor, close => [h("p", {}, h("b", {}, title)),
    choices.map(([label, run]) => h("button", { type: "button", onclick: () => { close(); run(); } }, label))]);
}
const SCROBBLERS = [["lastfm", "Last.fm"], ["librefm", "Libre.fm"], ["listenbrainz", "ListenBrainz"], ["custom", "Self-hosted"]];
const scrobbleLink = (href, text) => h("a", { href, target: "_blank", rel: "noopener noreferrer" }, text);
const scrobbleInput = (label, type = "password") => h("input", { class: "inp", type, placeholder: label, "aria-label": label,
  autocomplete: "off", spellcheck: "false", autocapitalize: "none", maxlength: 512 });

function scrobbleSettings(services) {
  const user = S.me.id;
  const panel = h("section", { class: "card scrobbling", id: "prefs-scrobbling" }, h("h2", {}, "Scrobbling"),
    h("p", {}, "Share your music history with the accounts you connect. For songs longer than 30 seconds, Trill sends the artist, title, album, duration and start time after half the song or four minutes, whichever comes first."));
  if (!services) { panel.append(h("p", {}, "Couldn’t load scrobbling settings.")); return panel; }
  function row(service, name, settings) {
    const { allowed, account, base, revision } = settings;
    const controls = h("div", { class: "windows" });
    const line = h("div", { class: "field" }, h("span", {}, name, service === "custom" ? h("small", {}, base || "ListenBrainz API") : null), controls);
    const button = (title, run) => h("button", { type: "button", class: "btn quiet", onclick: act(async (e) => {
      const button = e.currentTarget;
      button.disabled = true;
      try { await run(); } finally { button.disabled = false; }
    }) }, title);
    const update = async (action, token) => {
      const result = await api("POST", "/api/me/scrobbling", { user, service, revision, action, token });
      if (result.error) throw new Error(result.error);
      if (action === "begin") return result;
      const next = await api("GET", "/api/me/prefs");
      if (!next.scrobbling) throw new Error(next.error || "Reload Preferences for the latest status.");
      line.replaceWith(row(service, name, next.scrobbling[service]));
    };
    if (!allowed) controls.append(h("small", {}, S.admin ? h("a", { href: "#/settings/security/scrobbling" }, "Off in Security") : "Off for this household"));
    if (account) {
      const status = account.enabled ? "Connected" : "Paused";
      controls.append(h("div", { class: "bar-row" }, h("b", {}, status),
        allowed ? button(account.enabled ? "Pause" : "Resume", () => update(account.enabled ? "pause" : "resume")) : null,
        button("Disconnect", () => update("disconnect"))));
      if (account.last_sent) controls.append(h("small", {}, "Last sent " + ago(account.last_sent)));
      if (account.queued) controls.append(h("small", {}, `${account.queued} waiting to send`));
      if (account.error) controls.append(h("small", {}, account.error));
    } else if (allowed && (service === "lastfm" || service === "librefm")) {
      const start = button("Connect", async () => {
        const auth = await update("begin");
        controls.replaceChildren(scrobbleLink(auth.url, `Approve Trill on ${name} ↗`),
          h("small", {}, "Come back here after approving access."),
          h("div", { class: "bar-row" }, button("Finish connecting", () => update("connect", auth.token)),
            button("Cancel", () => controls.replaceChildren(start))));
      });
      controls.append(start);
    } else if (allowed) {
      const token = scrobbleInput(service === "custom" ? "Server token or API key" : "ListenBrainz user token");
      controls.append(token, h("div", { class: "bar-row" }, button("Connect", () => update("connect", token.value.trim())),
        service === "listenbrainz" ? scrobbleLink("https://listenbrainz.org/settings/", "Find your token ↗") : h("small", {}, "Checked on the first play.")));
    }
    return line;
  }
  panel.append(...SCROBBLERS.map(([id, name]) => row(id, name, services[id])),
    h("div", { class: "field" }, h("span", {}, "stats.fm"), h("small", {}, "stats.fm doesn't publish an API for sending plays from Trill.")));
  return panel;
}

function scrobbleSecurity(services) {
  const panel = h("section", { class: "card scrobbling", id: "security-scrobbling" }, h("h2", {}, "Scrobbling"),
    h("p", {}, "Choose which services people can connect in Preferences. Switching one off stops sharing for everyone and clears unsent plays. Accounts stay connected."));
  if (!services) { panel.append(h("p", {}, "Couldn’t load scrobbling settings.")); return panel; }
  function row(service, name, settings) {
    const { allowed, configured, base, revision } = settings;
    const controls = h("div", { class: "windows" });
    const save = async (on, extra = {}) => {
      const result = await api("PUT", "/api/security/scrobbling", { service, revision, allowed: on, ...extra });
      if (result.error) throw new Error(result.error);
      toast(`${name} ${on ? "allowed" : "off"}`);
      if (result.scrobbling) line.replaceWith(row(service, name, result.scrobbling[service]));
      else route();
    };
    const toggle = h("input", { type: "checkbox", checked: allowed, disabled: !configured, onchange: act(async () => {
      toggle.disabled = true;
      try { await save(toggle.checked); } catch (e) { toggle.checked = allowed; throw e; } finally { toggle.disabled = false; }
    }) });
    controls.append(h("label", { class: "switch" }, toggle, "Allow people to connect"));
    if (service === "lastfm" || service === "custom") {
      const last = service === "lastfm";
      const key = scrobbleInput("API key", "text"), secret = scrobbleInput("Shared secret"), url = scrobbleInput("ListenBrainz API base URL", "url");
      url.value = base;
      controls.append(h("details", { open: !configured }, h("summary", {}, configured ? "Change settings" : "Set up"),
        h("div", { class: "windows" },
          last ? [h("small", {}, scrobbleLink("https://www.last.fm/api/account/create", "Register an application ↗"), " for this Trill server."), key, secret]
            : [url, h("small", {}, "For Maloja, use https://music.example.org/apis/listenbrainz. Trill adds /1/submit-listens. Private IPs and ports need an entry in network.private_media.")],
          h("button", { type: "button", class: "btn quiet", onclick: act(async () => {
            const extra = last ? { key: key.value.trim(), secret: secret.value.trim() } : { base: url.value.trim() };
            if (last ? !extra.key || !extra.secret : !extra.base) throw new Error("Complete the service settings first.");
            if (configured && !await ask("Changing these settings disconnects everyone from this service and clears unsent plays. Continue?")) return;
            await save(configured ? allowed : true, extra);
          }) }, configured ? "Save changes" : "Save and allow"))));
    }
    const line = h("div", { class: "field" }, h("span", {}, name, base ? h("small", {}, base) : null), controls);
    return line;
  }
  panel.append(...SCROBBLERS.map(([id, name]) => row(id, name, services[id])));
  return panel;
}

async function preferencesView(section) {
  if (!S.me) return h("section", { class: "card" }, h("h2", {}, "Preferences"),
    h("p", {}, S.people?.length ? "Choose who's listening (from the players list) to see your own preferences." : "Preferences belong to people. Add people in Settings, Security, then each can choose their own."));
  const r = await api("GET", "/api/me/prefs");
  if (r.error) throw new Error(r.error);
  const pr = S.prefs = r.prefs;
  const save = (change) => act(() => savePrefs(change))();
  const option = (value, label, current) => h("option", { value: value ?? "", selected: (current ?? "") === (value ?? "") ? true : null }, label);
  // A select whose "" option means "not set" (null).
  const pick = (key, options, toValue = (v) => v) => h("select", { onchange: (e) => save({ [key]: e.target.value === "" ? null : toValue(e.target.value) }) },
    options.map(([value, label]) => option(value == null ? null : String(value), label, pr[key] == null ? null : String(pr[key]))));
  const tri = (key, on, off) => pick(key, [[null, "As each player is set"], [true, on], [false, off]], (v) => v === "true");
  const field = (label, hint, control) => h("label", { class: "field" }, h("span", {}, label, hint ? h("small", {}, hint) : null), control);
  const check = (key, text) => h("label", { class: "switch" }, h("input", { type: "checkbox", checked: pr[key] ? true : null, onchange: (e) => save({ [key]: e.target.checked }) }), text);
  const minutes = (m) => `${m} minutes`;
  const hours = [17, 18, 19, 20, 21, 22].map((hr) => [hr, new Date(2000, 0, 1, hr).toLocaleTimeString([], { hour: "numeric", minute: "2-digit" })]);
  const reminder = h("input", { type: "time", class: "inp", value: pr.bedtime_reminder || (S.me.role === "child" ? "19:00" : "21:00"),
    onchange: (e) => e.target.value && act(async () => { await savePrefs({ bedtime_reminder: e.target.value }); refreshBedtimeBanner(); })() });
  const off = (await rememberPlayers()).filter((p) => !S.players.some((c) => c.playerid === p.playerid) && (p.customised || p.playerid === pr.home_player));
  const players = [...S.players, ...off.map((p) => ({ ...p, name: `${p.name} (off)` }))].sort((a, b) => a.name.localeCompare(b.name));
  if (pr.home_player && !players.some((p) => p.playerid === pr.home_player)) players.push({ playerid: pr.home_player, name: "A player that isn't connected" });
  const page = h("div", { class: "prefs" },
    h("p", { class: "muted prefs-who" }, `Your own settings, ${S.me.name}. They follow you to every player and device.`),
    h("section", { class: "card", id: "prefs-playing" }, h("h2", {}, "Playing music"),
      field("DJ mode for new queues", "Keeps about ten similar songs coming up in a queue you start.", tri("new_queue_dj", "On", "Off")),
      field("Protect new queues", "A protected queue isn't replaced: what you play next is added to its end.", tri("new_queue_protected", "Protected", "Not protected")),
      h("div", { class: "field" }, h("span", {}, "Explicit songs", h("small", {}, "Hidden from song lists, and skipped on any player while you're listening.")), check("hide_explicit", "Leave out explicit songs"))),
    scrobbleSettings(r.scrobbling),
    h("section", { class: "card", id: "prefs-bedtime" }, h("h2", {}, "Bedtime"),
      h("p", {}, "A bedtime story replays a little of last night's book, plays on for a while, then fades out and switches the player off."),
      field("Show the bedtime reminder from", "The bedtime book banner appears from this time until morning.", reminder),
      field("Audiobooks become bedtime stories", "From this time until 6am, playing a book starts a bedtime story.",
        pick("bedtime_from_hour", [...hours.map(([hr, label]) => [hr, `From ${label}`]), [null, "Only when I choose Bedtime story"]], Number)),
      field("Start from", "You were awake when you last touched the player, by resuming, skipping or extending. If you usually drop off ten minutes later, start there.",
        pick("bedtime_asleep_min", [[null, "A set time before it stopped"], ...[...new Set([2, 5, 10, 15, 20, 30, 45, 60, pr.bedtime_asleep_min || 10])].sort((a, b) => a - b).map((m) => [m, `${m} minutes after I last touched it`])], Number)),
      field("Go back", "How long before it stopped, when that's what you start from or Trill doesn't know when you last touched it.", pick("bedtime_recap_min", [[0, "Don't go back"], ...[5, 10, 15, 20, 30, 45, 60, 90, 120].map((m) => [m, minutes(m)])], Number)),
      field("Then play for", null, pick("bedtime_new_min", [...[10, 15, 20, 30, 45, 60, 90, 100, 120, 180].map((m) => [m, minutes(m)])], Number))),
    h("section", { class: "card", id: "prefs-app" }, h("h2", {}, "This app"),
      field("Theme", null, pick("theme", [["auto", "Same as this device"], ["light", "Light"], ["dark", "Dark"]])),
      field("Open at", "When Trill opens without a page to go to.", pick("start_page", [["music", "Music"], ["books", "Audiobooks"], ["radio", "Radio"], ["now", "Now playing"]])),
      field("Player to control", "Which player Trill picks when it opens.", pick("home_player", [[null, "The last one used on this device"], ...players.map((p) => [p.playerid, playerOption(p)])]))));
  if (section) requestAnimationFrame(() => $(`#prefs-${section}`, page)?.scrollIntoView({ block: "start" }));
  return page;
}

const ACTIVITY_KINDS = [
  ["", "All events"],
  ["player.play,guide.play,tour.play", "What was played"],
  ["player.play,player.command", "Playing and controls"],
  ["player.connected,player.disconnected,player.forgotten", "Connections"],
  ["album.removed,album.remove_failed,album.restored", "Library"],
];
const ACTIVITY_RANGES = [["1h", "Hour", 3600e3], ["24h", "24 hours", 86400e3], ["7d", "7 days", 7 * 86400e3],
  ["30d", "30 days", 30 * 86400e3], ["all", "All", 0]];
// Older events only recorded the command's name.
const ACTIVITY_OLD = { "play": "Played", "stop": "Stopped", "pause": "Paused or resumed", "power": "Switched on or off",
  "sync": "Changed its group", "sleep": "Set the sleep timer", "time": "Moved within the song",
  "mixer volume": "Changed the volume", "mixer muting": "Muted or unmuted", "playlist play": "Played something",
  "playlist load": "Played something", "playlist add": "Added to the queue", "playlist insert": "Queued something next",
  "playlist index": "Jumped in the queue", "playlist jump": "Jumped in the queue", "playlist delete": "Removed a song from the queue",
  "playlist clear": "Cleared the queue", "playlist move": "Moved a song in the queue", "playlist shuffle": "Changed shuffle",
  "playlist repeat": "Changed repeat", "playlist control": "Played from the library", "queue restore": "Restored an earlier queue" };
const ACTIVITY_EVENT = { "player.play": ["Played", "play"], "guide.play": ["Played", "play"], "tour.play": ["Played", "play"],
  "player.command": ["Control", "quiet"], "player.connected": ["Connected", "good"],
  "player.disconnected": ["Disconnected", "quiet"], "player.forgotten": ["Forgotten", "quiet"], "album.removed": ["Album removed", "library"],
  "album.restored": ["Album put back", "library"], "album.remove_failed": ["Removal failed", "bad"] };

function activityWhat(event) {
  switch (event.kind) {
    case "player.connected": return event.detail.match(/\(([^)]*)\)\s*$/)?.[1] ? `from ${event.detail.match(/\(([^)]*)\)\s*$/)[1]}` : "";
    case "player.disconnected": case "player.forgotten": return event.detail.replace(/^[^:]*:\s*/, "");
    case "player.command": return ACTIVITY_OLD[event.detail] || event.detail;
    case "player.play": {
      // The name of what was played opens it.
      const [, before, name, after] = event.detail.match(/^([^“]*)(“.*”)([^”]*)$/) || [null, "", event.detail, ""];
      const away = event.link && !event.link.startsWith("#");
      return event.link ? [before, h("a", { href: event.link, ...(away ? { target: "_blank", rel: "noopener" } : {}) }, name), after] : event.detail;
    }
    default: return event.detail;
  }
}
// Volume changes less than a minute apart are one movement. The server
// records them that way; this does the same for older events. Newest first.
const VOLUME_GAP = 60_000;
function volumeMove(event) {
  const [, from, to] = (event.kind === "player.command" && event.detail.match(/^Volume (?:from (\d+) to|set to) (\d+)$/)) || [];
  return to == null ? null : { from: +(from ?? to), to: +to };
}
function mergeVolume(events) {
  const open = new Map(), rows = [];
  for (const event of events) {
    const move = volumeMove(event);
    if (!move) { rows.push(event); continue; }
    const key = [event.player, event.user_id, event.source].join("|");
    const later = open.get(key);
    if (later && later.oldest - event.at <= VOLUME_GAP) {
      later.oldest = event.at;
      later.from = move.from;
      later.row.detail = later.from === later.to ? `Volume set to ${later.to}` : `Volume from ${later.from} to ${later.to}`;
    } else {
      const row = { ...event };
      open.set(key, { ...move, oldest: event.at, row });
      rows.push(row);
    }
  }
  return rows;
}

// A <input type=datetime-local> value for a time, and back.
const localInput = (ms) => { const d = new Date(ms - new Date(ms).getTimezoneOffset() * 60000); return d.toISOString().slice(0, 16); };
const fromLocalInput = (value) => value ? new Date(value).getTime() : null;

// The last look at the log, to go back to from something opened in it.
let activityLast = null;
async function activityView(only) {
  const entry = entryKey(), back = activityLast?.entry === entry ? activityLast.look() : null;
  const st = { range: only ? "30d" : "24h", since: null, until: null, at: null, events: [], older: true, newer: false, summary: null, busy: false, token: 0 };
  const search = h("input", { class: "inp", type: "search", placeholder: "Search", "aria-label": "Search activity" });
  const player = h("select", { class: "inp", "aria-label": "Player" });
  // Every player that has done something, whether or not it's connected now.
  // Until the log has loaded (and says which), the connected ones.
  function fillPlayers(active) {
    const chosen = player.value || only || "";
    const connected = new Set(S.players.map((p) => p.playerid));
    const listed = (p) => p.playerid === chosen || (active ? active.has(p.playerid) : connected.has(p.playerid));
    const on = S.players.filter(listed);
    const off = [...S.known.values()].filter((p) => !connected.has(p.playerid) && listed(p));
    if (chosen && !connected.has(chosen) && !S.known.has(chosen)) off.push({ playerid: chosen, name: playerName(chosen) });
    off.sort((a, b) => (a.name || a.playerid).localeCompare(b.name || b.playerid));
    const uses = new Map();
    for (const p of [...on, ...off]) uses.set(playerOption(p), (uses.get(playerOption(p)) || 0) + 1);
    const option = (p) => {
      const label = playerOption(p);
      return h("option", { value: p.playerid }, uses.get(label) > 1 ? `${label}, ${p.modelname || p.playerid}` : label);
    };
    st.active = active;
    fill(player, h("option", { value: "" }, "All players"), on.map(option),
      off.length ? h("optgroup", { label: "Not connected" }, off.map(option)) : null);
    player.value = chosen;
    only = null;
  }
  fillPlayers();
  const person = h("select", { class: "inp", "aria-label": "Person" }, h("option", { value: "" }, "Everyone"),
    (S.people || []).map((p) => h("option", { value: p.name }, p.name)));
  const kind = h("select", { class: "inp", "aria-label": "Kind of event" },
    ACTIVITY_KINDS.map(([value, label]) => h("option", { value }, label)));
  const from = h("input", { class: "inp", type: "datetime-local", "aria-label": "From" });
  const to = h("input", { class: "inp", type: "datetime-local", "aria-label": "To" });
  const ranges = h("div", { class: "seg tight", role: "group", "aria-label": "Time range" },
    ACTIVITY_RANGES.map(([id, label]) => h("button", { type: "button", "data-range": id, onclick: act(() => setRange(id)) }, label)));
  const live = h("input", { type: "checkbox", checked: true });
  const count = h("span", { class: "act-count" });
  const latest = h("button", { type: "button", class: "btn quiet act-latest", hidden: true,
    onclick: act(async () => { st.at = null; await reload(); }) }, "Back to now");
  const timeline = h("div", { class: "act-timeline", role: "group", "aria-label": "Activity over time: choose a time to go to it" });
  const shown = h("div", { class: "act-shown", "aria-hidden": "true" });
  timeline.append(shown);
  const axis = h("div", { class: "act-axis", "aria-hidden": "true" });
  const body = h("tbody");
  const status = h("div", { class: "act-status muted" });
  const scroll = h("div", { class: "act-scroll" },
    h("table", { class: "act-table" },
      h("colgroup", {}, ["time", "player", "event", "what", "person", "source"].map((c) => h("col", { class: `c-${c}` }))),
      h("thead", {}, h("tr", {}, ["Time", "Player", "Event", "What happened", "Person", "From"].map((l) => h("th", { scope: "col" }, l)))),
      body),
    status);

  const now = () => Date.now();
  function windowSpan() {
    const until = st.until ?? now();
    const first = st.summary?.first ?? until - 86400e3;
    return [st.since ?? first, until];
  }
  function bucketFor([a, b]) {
    const span = Math.max(b - a, 3600e3);
    for (const size of [60e3, 300e3, 900e3, 3600e3, 3 * 3600e3, 6 * 3600e3, 86400e3, 7 * 86400e3]) if (span / size <= 160) return size;
    return 30 * 86400e3;
  }
  function params(extra = {}) {
    const q = new URLSearchParams({ q: search.value.trim(), player: player.value, user: person.value, kind: kind.value });
    if (st.since != null) q.set("since", Math.floor(st.since));
    if (st.until != null) q.set("until", Math.floor(st.until));
    for (const [k, v] of Object.entries(extra)) if (v != null) q.set(k, v);
    for (const [k, v] of [...q]) if (v === "") q.delete(k);
    return q;
  }

  function setRange(id) {
    st.range = id;
    const span = ACTIVITY_RANGES.find(([r]) => r === id)?.[2];
    st.until = null;
    st.since = span ? now() - span : null;
    st.at = null;
    paintRange();
    return reload();
  }
  function paintRange() {
    for (const b of ranges.children) b.setAttribute("aria-pressed", String(b.dataset.range === st.range));
    from.value = st.since != null ? localInput(st.since) : "";
    to.value = st.until != null ? localInput(st.until) : "";
  }

  const dayFmt = new Intl.DateTimeFormat(undefined, { weekday: "short", day: "numeric", month: "short" });
  const timeFmt = new Intl.DateTimeFormat(undefined, { hour: "2-digit", minute: "2-digit", second: "2-digit" });
  function row(event, previous) {
    const [label, tone] = ACTIVITY_EVENT[event.kind] || [event.kind, "quiet"];
    const day = dayFmt.format(event.at);
    const sameDay = previous && dayFmt.format(previous.at) === day;
    const name = event.player ? playerName(event.player) || event.player : "";
    const pick = (select, value) => (e) => { e.preventDefault(); select.value = value; act(reload)(); };
    return h("tr", { class: `tone-${tone}`, "data-at": event.at },
      h("td", { class: "c-time" }, h("time", { datetime: new Date(event.at).toISOString(), title: new Date(event.at).toLocaleString() },
        h("span", { class: sameDay ? "act-day same" : "act-day" }, day), " ", timeFmt.format(event.at))),
      h("td", {}, name ? h("a", { href: "#", class: "act-pick", title: `Only ${name}`, onclick: pick(player, event.player) }, name) : ""),
      h("td", {}, h("span", { class: "act-kind" }, label)),
      h("td", { class: "c-what" }, activityWhat(event)),
      h("td", {}, event.user ? h("a", { href: "#", class: "act-pick", title: `Only ${event.user}`, onclick: pick(person, event.user) }, event.user) : ""),
      h("td", { class: "c-source" }, event.source || ""));
  }
  function render() {
    const events = mergeVolume(st.events);
    body.replaceChildren(...events.map((e, i) => row(e, events[i - 1])));
    status.textContent = st.busy ? "Loading…" : !st.events.length ? "Nothing in this window" : st.older ? "" : "That's everything";
    paintShown();
  }
  function append(events, atTop) {
    if (atTop) {
      const view = page();
      const before = view.scrollHeight;
      st.events = events.concat(st.events);
      render();
      if (view.scrollTop > 0 || st.at != null) view.scrollTop += view.scrollHeight - before;
    } else { st.events = st.events.concat(events); render(); }
  }

  function paintTimeline() {
    const sum = st.summary;
    timeline.replaceChildren(shown);
    if (!sum) return;
    const [a, b] = windowSpan();
    const size = sum.bucket;
    const counts = new Map(sum.buckets.map(([start, n]) => [start, n]));
    const max = Math.max(1, ...counts.values());
    const startAt = Math.floor(a / size) * size;
    const label = (t) => {
      const sameDay = dayFmt.format(t) === dayFmt.format(now());
      return `${sameDay ? "" : `${dayFmt.format(t)} `}${size >= 86400e3 ? "" : timeFmt.format(t).slice(0, 5)}`.trim();
    };
    axis.replaceChildren(h("span", {}, label(startAt)), h("span", {}, label(startAt + (b - startAt) / 2)),
      h("span", {}, st.until == null ? "now" : label(b)));
    for (let t = startAt; t <= b; t += size) {
      const n = counts.get(t) || 0;
      const label = `${dayFmt.format(t)} ${timeFmt.format(t).slice(0, 5)}: ${n} event${n === 1 ? "" : "s"}`;
      timeline.append(h("button", { type: "button", class: "act-bar", title: label, "aria-label": label,
        style: `--h:${n ? Math.max(8, Math.round(n / max * 100)) : 0}%`, onclick: act(() => jump(t + size - 1)) }));
    }
    paintShown();
  }
  // Show which part of the timeline the table is showing.
  function paintShown() {
    const sum = st.summary;
    if (!sum || !st.events.length) { shown.hidden = true; return; }
    const rows = [...body.children];
    const box = page().getBoundingClientRect();
    const visible = rows.filter((r) => { const b = r.getBoundingClientRect(); return b.bottom > box.top && b.top < box.bottom; });
    if (!visible.length) { shown.hidden = true; return; }
    const [a, b] = windowSpan();
    const startAt = Math.floor(a / sum.bucket) * sum.bucket;
    const span = Math.max(1, b - startAt);
    const newest = +visible[0].dataset.at, oldest = +visible.at(-1).dataset.at;
    shown.hidden = false;
    shown.style.left = `${Math.max(0, (oldest - startAt) / span * 100)}%`;
    shown.style.width = `max(3px, ${Math.max(0, (newest - oldest) / span * 100)}%)`;
  }

  async function fetchEvents(extra) {
    const result = await api("GET", `/api/activity?${params(extra)}`);
    if (result.error) throw new Error(result.error);
    return result;
  }
  async function reload() {
    const mine = ++st.token;
    st.busy = true; st.events = []; render();
    const [a, b] = [st.since, st.until];
    const result = await fetchEvents({ at: st.at, limit: 150, bucket: bucketFor([a ?? (st.summary?.first ?? now() - 86400e3), b ?? now()]) });
    if (mine !== st.token) return;
    st.busy = false;
    st.summary = result.summary;
    st.events = result.events;
    for (const [id, name] of Object.entries(result.players || {})) S.known.set(id, { ...S.known.get(id), playerid: id, name });
    fillPlayers(result.active_players && new Set(result.active_players));
    st.older = result.events.length >= 150;
    st.newer = st.at != null;
    paintCount();
    render();
    const view = page();
    if (view.scrollTop > scroll.offsetTop) view.scrollTop = Math.max(0, scroll.offsetTop - 260);
    paintTimeline();
  }
  // Go to a time: the table starts there, with what came just after it
  // loaded above so there's something to scroll up to.
  async function jump(at) {
    st.at = at;
    await reload();
    await loadNewer();
  }
  async function loadOlder() {
    if (st.busy || !st.older || !st.events.length) return;
    st.busy = true;
    const mine = st.token;
    const result = await fetchEvents({ at: st.at, before: st.events.at(-1).id, limit: 150 }).finally(() => { st.busy = false; });
    if (mine !== st.token) return;
    st.older = result.events.length >= 150;
    append(result.events, false);
  }
  async function loadNewer() {
    if (st.busy || !st.newer || !st.events.length) return;
    st.busy = true;
    const mine = st.token;
    const saved = st.at; st.at = null;
    const result = await fetchEvents({ after: st.events[0].id, asc: "true", limit: 150 }).finally(() => { st.busy = false; st.at = saved; });
    if (mine !== st.token) return;
    if (result.events.length < 150) { st.newer = false; st.at = null; latest.hidden = true; }
    append(result.events.reverse(), true);
  }

  // The page scrolls, not the table: more loads near the bottom, and after
  // a jump, newer events load when the top of the table comes into view.
  const page = () => scroll.closest(".view") || document.scrollingElement;
  let ticking = false;
  function scrolled() {
    if (ticking) return;
    ticking = true;
    requestAnimationFrame(() => {
      ticking = false;
      paintShown();
      const view = page();
      if (view.scrollTop + view.clientHeight > view.scrollHeight - 600) act(loadOlder)();
      if (scroll.getBoundingClientRect().top > view.getBoundingClientRect().top - 300) act(loadNewer)();
    });
  }
  // Listen at the document (scroll events from the page's scroller reach it
  // when captured), and stop once this view has gone.
  const onScroll = () => { if (scroll.isConnected) scrolled(); else document.removeEventListener("scroll", onScroll, true); };
  document.addEventListener("scroll", onScroll, { capture: true, passive: true });
  window.addEventListener("resize", paintShown);

  // Live: new events appear at the top while the window runs to now.
  async function follow() {
    if (!scroll.isConnected) return;
    if (live.checked && !document.hidden && st.until == null && !st.newer && !st.busy && st.events.length) {
      const mine = st.token;
      const result = await fetchEvents({ after: st.events[0].id, asc: "true", limit: 150 }).catch(() => null);
      if (result?.events?.length && mine === st.token && scroll.isConnected) {
        append(result.events.reverse(), page().scrollTop > scroll.offsetTop);
        if (st.summary) { st.summary.total += result.events.length; count.textContent = `${st.summary.total.toLocaleString()} events`; }
      }
    }
    setTimeout(follow, 4000);
  }

  let typing = 0;
  search.addEventListener("input", () => { clearTimeout(typing); typing = setTimeout(act(reload), 300); });
  for (const select of [player, person, kind]) select.addEventListener("change", act(reload));
  from.addEventListener("change", act(async () => { st.since = fromLocalInput(from.value); st.range = ""; st.at = null; paintRange(); await reload(); }));
  to.addEventListener("change", act(async () => { st.until = fromLocalInput(to.value); st.range = ""; st.at = null; paintRange(); await reload(); }));

  const fields = { search, player, person, kind };
  const paintCount = () => {
    latest.hidden = st.at == null;
    count.textContent = `${st.summary.total.toLocaleString()} event${st.summary.total === 1 ? "" : "s"}`;
  };
  activityLast = { entry, look: () => ({ st: { ...st }, live: live.checked, fields: Object.fromEntries(Object.entries(fields).map(([k, el]) => [k, el.value])) }) };
  if (back?.st.events.length) {
    // The same rows, so the page goes back to where it was in them.
    Object.assign(st, back.st, { busy: false, token: 0 });
    only = back.fields.player;
    fillPlayers(st.active);
    for (const [k, el] of Object.entries(fields)) el.value = back.fields[k];
    live.checked = back.live;
    paintRange();
    paintCount();
    render();
    paintTimeline();
  } else {
    st.since = now() - ACTIVITY_RANGES.find(([id]) => id === st.range)[2];
    paintRange();
    await reload();
  }
  setTimeout(follow, 4000);
  return h("section", { class: "card act-card" },
    h("div", { class: "act-head" }, h("h2", {}, "Activity"), count, latest,
      h("label", { class: "act-live" }, live, "Live")),
    h("form", { class: "act-filters", role: "search", onsubmit: (e) => { e.preventDefault(); act(reload)(); } },
      search, player, person, kind,
      h("div", { class: "act-window" }, ranges,
        h("label", { class: "act-when" }, h("span", {}, "From"), from),
        h("label", { class: "act-when" }, h("span", {}, "To"), to))),
    timeline, axis, scroll);
}

async function pluginChange(plugin, change) {
  const saved = await api("PUT", `/api/plugins/${enc(plugin.id)}`, change);
  if (!saved.ok) throw new Error(saved.error || "Could not update plugin");
  return saved.plugin;
}

function pluginPermissions(plugin, onEnabled) {
  const checks = plugin.permissions.map((permission) => h("label", { class: "field plugin-permission" },
    h("span", {}, permission.name, h("small", {}, permission.description,
      permission.id === "network" && plugin.lan_hosts?.length ? ` It may reach ${plugin.lan_hosts.join(", ")} on your home network.` : "")),
    h("input", { type: "checkbox", value: permission.id, checked: permission.granted })));
  const dialog = h("dialog", { class: "dlg", "aria-label": `Permissions for ${plugin.name}` },
    h("div", { class: "dlg-head" }, h("h2", {}, `Enable ${plugin.name}`)),
    h("form", { onsubmit: act(async (event) => {
      event.preventDefault();
      const button = event.target.querySelector('button[type="submit"]');
      button.disabled = true;
      try {
        const grants = Array.from(event.target.querySelectorAll("input:checked"), (input) => input.value);
        const saved = await pluginChange(plugin, { action: "enable", grants });
        dialog.close();
        await onEnabled(saved);
      } finally { button.disabled = false; }
    }) },
      h("div", { class: "dlg-body" }, checks),
      h("div", { class: "dlg-foot" },
        h("button", { class: "btn quiet", type: "button", onclick: () => dialog.close() }, "Cancel"),
        h("button", { class: "btn", type: "submit" }, "Grant permissions and enable"))));
  dialog.addEventListener("close", () => dialog.remove());
  showDialog(dialog);
}

// A plugin's own settings (its manifest's fields). Secrets are never sent
// back: the box is empty, says whether one is set, and stays as it is if left empty.
function pluginField(f) {
  const hint = f.description ? h("small", {}, f.description) : null;
  if (f.kind === "toggle") {
    return h("label", { class: "switch" }, h("input", { type: "checkbox", name: f.id, checked: f.value ? true : null }), f.label, hint);
  }
  const input = f.kind === "choice"
    ? h("select", { class: "inp", name: f.id }, f.choices.map(([value, label]) => h("option", { value, selected: f.value === value ? true : null }, label)))
    : h("input", {
      class: "inp", name: f.id, type: f.kind === "secret" ? "password" : f.kind === "number" ? "number" : "text",
      value: f.kind === "secret" ? "" : f.value ?? "", autocomplete: "off",
      placeholder: f.kind === "secret" ? (f.set ? "Set (type to replace)" : f.built_in ? "Using the one built into Trill" : "Not set") : null,
    });
  return h("label", { class: "field" }, h("span", {}, f.label, hint), input);
}
function pluginFieldValues(form, fields) {
  const values = {};
  for (const f of fields) {
    const el = form.elements[f.id];
    if (!el) continue;
    if (f.kind === "toggle") values[f.id] = el.checked;
    else if (f.kind === "number") values[f.id] = Number(el.value);
    else if (f.kind === "secret") values[f.id] = el.value === "" ? null : el.value;
    else values[f.id] = el.value;
  }
  return values;
}

function configurePlugin(plugin, onSaved) {
  const fields = plugin.fields || [];
  const timing = h("input", {
    class: "inp", type: "number", name: "timing", value: plugin.timing_ms / 1000, min: -120, max: 120, step: 0.001,
  });
  const dialog = h("dialog", { class: "dlg", "aria-label": `${plugin.name} settings` },
    h("div", { class: "dlg-head" }, h("h2", {}, `${plugin.name} settings`)),
    h("form", { onsubmit: act(async (event) => {
      event.preventDefault();
      const patch = { action: "settings" };
      if (plugin.settings.timing) patch.timing_ms = Math.round(Number(timing.value) * 1000);
      if (fields.length) patch.values = pluginFieldValues(event.target, fields);
      const saved = await pluginChange(plugin, patch);
      dialog.close();
      await onSaved(saved);
    }) },
      h("div", { class: "dlg-body" },
        plugin.id === "bbc" ? h("button", { class: "btn quiet", type: "button", onclick: () => {
          dialog.close(); bbcAccount(plugin, onSaved);
        } }, plugin.bbc_authenticated ? "Manage BBC sign-in" : "BBC sign-in") : null,
        plugin.settings.stations && plugin.active ? h("button", { class: "btn quiet", type: "button", onclick: act(async () => {
          dialog.close();
          await stationChooser(plugin);
        }) }, "Default stations") : null,
        plugin.settings.timing ? h("label", { class: "field" },
          h("span", {}, "Radio timing (seconds)", h("small", {}, "Adjust the timing of programme information and lyrics.")), timing) : null,
        fields.map(pluginField)
      ),
      h("div", { class: "dlg-foot" },
        h("button", { class: "btn quiet", type: "button", onclick: () => dialog.close() }, "Cancel"),
        h("button", { class: "btn", type: "submit" }, "Save"))));
  dialog.addEventListener("close", () => dialog.remove());
  showDialog(dialog);
}

async function changeBbcSession(payload) {
  const result = await api("PUT", "/api/plugins/bbc/session", payload);
  if (!result.ok) throw new Error(result.error || "Could not update the BBC sign-in");
  return result.plugin;
}

function bbcAccount(plugin, onSaved) {
  const email = h("input", { class: "inp", name: "email", type: "email", autocomplete: "section-bbc username", required: true, maxlength: 320 });
  const password = h("input", { class: "inp", name: "password", type: "password", autocomplete: "section-bbc current-password", required: true, maxlength: 4096 });
  const status = h("p", { class: "muted", role: "status" }, plugin.bbc_authenticated ? "BBC account connected."
    : plugin.active ? "Use your BBC account. Trill keeps the session and discards your password after sign-in."
    : "Enable BBC Sounds before signing in.");
  const cancel = h("button", { class: "btn quiet", type: "button", onclick: () => dialog.close() }, "Cancel");
  const signIn = h("button", { class: "btn", type: "submit" }, "Sign in");
  const signOut = plugin.bbc_authenticated ? h("button", { class: "btn quiet", type: "button",
    onclick: act(() => save({ action: "sign_out" })) }, "Sign out") : null;
  const dialog = h("dialog", { class: "dlg", "aria-label": "BBC sign-in" },
    h("div", { class: "dlg-head" }, h("h2", {}, "BBC sign-in")),
    h("form", { onsubmit: act(async (event) => {
      event.preventDefault();
      if (plugin.active) await save({ action: "sign_in", email: email.value.trim(), password: password.value });
    }) },
      h("div", { class: "dlg-body" },
        plugin.active ? h("label", { class: "field" }, h("span", {}, "BBC email address"), email) : null,
        plugin.active ? h("label", { class: "field" }, h("span", {}, "BBC password"), password) : null),
      h("div", { class: "dlg-foot" }, status, signOut, cancel, plugin.active ? signIn : null)));
  const controls = [email, password, cancel, signIn, signOut].filter(Boolean);
  async function save(payload) {
    if (cancel.disabled) return;
    controls.forEach((control) => { control.disabled = true; });
    password.value = "";
    status.textContent = payload.action === "sign_in" ? "Signing in to BBC Sounds…" : "Signing out of BBC Sounds…";
    try {
      const saved = await changeBbcSession(payload);
      if (dialog.open) {
        dialog.close();
        await onSaved(saved);
      }
      toast(payload.action === "sign_in" ? "BBC account connected" : "Signed out of BBC Sounds");
    } catch (error) {
      status.textContent = error.message;
    } finally {
      controls.forEach((control) => { control.disabled = false; });
    }
  }
  dialog.addEventListener("cancel", (event) => { if (cancel.disabled) event.preventDefault(); });
  dialog.addEventListener("close", () => { password.value = ""; dialog.remove(); });
  showDialog(dialog);
}

// Which data providers Trill asks for each kind of data, in order; the
// first with an answer wins. A provider left out is never asked.
// Notes for the kinds where the order means a little more than that.
const KIND_NOTES = {
  artwork: "The first sure match is used. When you choose a cover yourself, every plugin listed offers its covers.",
  album_details: "Plugins further along fill in facts the earlier ones don't have, but never replace them.",
};
// One dense table: a row per kind, its plugins as chips in the order they're
// asked. Click a chip to switch it on or off; ‹ asks it earlier.
function dataProvidersCard(data, plugins, onChange) {
  let settings = structuredClone(data.settings), charts = {};
  const card = h("section", { class: "card data-providers" });
  api("GET", "/api/charts").then((r) => { charts = r || {}; draw(); }).catch(() => {});
  const save = act(async () => {
    const r = await api("PUT", "/api/data-providers", settings);
    if (!r.ok) throw new Error(r.error || "Couldn't save the lookup order");
    settings = structuredClone(r.data.settings);
    onChange?.(r.data);
    draw();
  });
  const providersFor = (kind) => plugins.filter((p) => p.provides?.includes(kind));
  function kindRow(kind) {
    const order = settings.order[kind.id] || [];
    const all = providersFor(kind.id);
    const asked = order.map((id) => all.find((p) => p.id === id)).filter(Boolean);
    const spare = all.filter((p) => !order.includes(p.id));
    const set = (next) => { settings.order[kind.id] = next; save(); };
    const earlier = (id) => {
      const i = order.indexOf(id);
      if (i > 0) set([...order.slice(0, i - 1), id, order[i - 1], ...order.slice(i + 1)]);
    };
    const why = (p) => !p.installed ? "not installed" : !p.active ? "switched off in Plugins" : "";
    const chip = (p, n) => h("span", { class: `lookup-chip${n ? " on" : ""}${why(p) ? " idle" : ""}` },
      n > 1 ? h("button", { class: "lookup-earlier", type: "button", title: `Ask ${p.name} earlier`, "aria-label": `Ask ${p.name} earlier`, onclick: () => earlier(p.id) }, "‹") : null,
      h("button", { type: "button", "aria-pressed": String(!!n), title: n ? `Asked ${ordinal(n)}${why(p) ? `, but ${why(p)}` : ""}. Click to stop asking ${p.name}.` : `Not asked${why(p) ? ` (${why(p)})` : ""}. Click to ask ${p.name} last.`,
        onclick: () => set(n ? order.filter((id) => id !== p.id) : [...order, p.id]) }, n ? h("b", {}, n) : "+", " ", p.name));
    const noLyrics = kind.id === "lyrics" && !(settings.online && order.some((id) => plugins.find((p) => p.id === id)?.active));
    return h("tr", {},
      h("th", { scope: "row" }, kind.label, KIND_NOTES[kind.id] ? h("small", {}, KIND_NOTES[kind.id]) : null,
        noLyrics ? h("small", { class: "warn" }, "Nothing looks up lyrics, so parental controls and baby mode miss explicit words in songs without lyrics.") : null),
      h("td", {}, all.length ? h("span", { class: "lookup-chips" }, asked.map((p, i) => chip(p, i + 1)), spare.map((p) => chip(p, 0)))
        : h("span", { class: "muted" }, "No plugin provides this yet.")));
  }
  function draw() {
    fill(card,
      h("div", { class: "head" }, h("h2", {}, "Where Trill looks things up"), h("span", { class: "grow" }),
        h("label", { class: "switch" }, h("input", { type: "checkbox", checked: settings.online ? true : null, onchange: (e) => { settings.online = e.target.checked; save(); } }), "Look things up online")),
      h("p", { class: "muted" }, "Tags and files in your music folders always come first. For anything missing, Trill asks the numbered plugins in order and stops at the first answer. Click a plugin to add or remove it; ‹ asks it earlier.",
        settings.online ? null : h("b", {}, " Online lookups are off, so no plugin is asked anything.")),
      h("table", { class: `lookup-table${settings.online ? "" : " offline"}` }, h("tbody", {}, data.kinds.map(kindRow))),
      h("label", { class: "field" },
        h("span", {}, "Keep downloaded lyrics", h("small", {}, "Only changes where new downloads go. Lyric files already next to your music stay and are always used first.")),
        h("select", { class: "inp", onchange: (e) => { settings.lyrics_storage = e.target.value; save(); } },
          h("option", { value: "sidecar", selected: settings.lyrics_storage === "sidecar" ? true : null }, "Next to the music (.lrc and .txt files)"),
          h("option", { value: "database", selected: settings.lyrics_storage === "database" ? true : null }, "In Trill's lyrics database"))),
      h("label", { class: "field" },
        h("span", {}, "Look things up ahead of time", h("small", {}, "Fetches similar artists, top tracks, records, credits, introductions and book descriptions for your whole library in the background, and keeps them up to date. Pages then open without waiting, and Best of mixes know which songs are popular. Introductions and biographies are saved beside the music as NFO files. Sends the names of all your artists, albums and books to the plugins above."),
          charts.albums ? h("small", {}, `So far: similar artists for ${charts.similar_done} and top tracks for ${charts.artists_done} of ${charts.artists} artists, and song popularity for ${charts.albums_done} of ${charts.albums} albums.`) : null),
        h("input", { type: "checkbox", checked: settings.charts_ahead ? true : null, onchange: (e) => { settings.charts_ahead = e.target.checked; save(); } })));
  }
  draw();
  return card;
}
const ordinal = (n) => n === 1 ? "first" : n === 2 ? "second" : n === 3 ? "third" : `${n}th`;

async function pluginsView() {
  const catalogue = await api("GET", "/api/plugins");
  let plugins = catalogue.plugins || [];
  // One list, like Lyrion's: everything, or only what's installed or not.
  const SHOW = [["all", "All"], ["installed", "Installed"], ["available", "Not installed"]];
  let tab = "all";
  const entries = h("div", {});
  const search = h("input", { class: "inp", type: "search", placeholder: "Find a plugin", "aria-label": "Find a plugin", oninput: draw });
  const tabs = SHOW.map(([name, label]) => h("button", {
    type: "button", "aria-pressed": String(tab === name), onclick: () => {
      tab = name;
      tabs.forEach((button, i) => button.setAttribute("aria-pressed", String(SHOW[i][0] === tab)));
      draw();
    },
  }, label));
  async function update(saved) {
    plugins = plugins.map((item) => item.id === saved.id ? saved : item);
    await refreshPluginNavigation();
    draw();
  }
  function draw() {
    const term = search.value.trim().toLowerCase();
    const matching = plugins.filter((p) => (tab === "all" || (tab === "installed") === !!p.installed) &&
      `${p.name} ${p.description}`.toLowerCase().includes(term));
    const card = (plugin) => {
      const status = plugin.error ? "Unavailable" : plugin.active ? "Enabled" : plugin.installed ? "Disabled" : "Available";
      const bbc = plugin.id === "bbc";
      const accountStatus = bbc && plugin.installed ? (plugin.bbc_authenticated ? "Signed in to BBC" : "Signed out of BBC") : null;
      const toggle = plugin.active
        ? h("button", { class: "btn quiet", type: "button", onclick: act(async () => update(await pluginChange(plugin, { action: "disable" }))) }, "Disable")
        : h("button", { class: "btn", type: "button", disabled: !!plugin.error, onclick: () => pluginPermissions(plugin, update) }, "Enable");
      const install = h("button", { class: "btn", type: "button", disabled: !!plugin.error, onclick: act(async () => {
        await update(await pluginChange(plugin, { action: "install" }));
        const installed = plugins.find((p) => p.id === plugin.id);
        pluginPermissions(installed, update);
      }) }, "Install");
      return h("article", { class: "card plugin-card" },
        h("img", { class: "plugin-icon", src: `/icons/${enc(plugin.id)}.png`, alt: "", width: 52, height: 52 }),
        h("div", { class: "plugin-summary" },
          h("h3", {}, plugin.name),
          h("small", { class: "muted" }, [plugin.publisher, plugin.version, plugin.local ? "Private" : null, status, accountStatus].filter(Boolean).join(" · ")),
          h("p", {}, plugin.description),
          plugin.sends ? h("p", { class: "muted plugin-sends" }, h("b", {}, "Shares: "), plugin.sends) : null,
          plugin.active && plugin.last_error ? h("p", { class: "warn" }, `Last lookup failed: ${plugin.last_error.error}`) : null,
          plugin.error ? h("p", { class: "warn" }, plugin.error) : null,
          h("details", {}, h("summary", {}, "Permissions"), h("ul", {}, plugin.permissions.map((permission) =>
            h("li", {}, `${permission.name} · ${permission.granted ? "Granted" : "Requires approval"}`)),
            plugin.lan_hosts?.length ? h("li", {}, `Home network: ${plugin.lan_hosts.join(", ")}`) : null,
            plugin.actions?.length ? h("li", {}, `Adds buttons: ${plugin.actions.map((a) => a.label).join(", ")}`) : null))),
        h("div", { class: "plugin-actions" }, plugin.installed ? [
          toggle,
          (plugin.settings.stations || plugin.settings.timing || plugin.fields?.length) ? h("button", { class: "btn quiet", type: "button", onclick: () => configurePlugin(plugin, update) }, "Configure") : null,
          bbc && plugin.bbc_authenticated ? h("button", { class: "btn quiet", type: "button",
            "aria-label": "Sign out of BBC Sounds", onclick: act(async (event) => {
              const button = event.currentTarget;
              button.disabled = true;
              try {
                await update(await changeBbcSession({ action: "sign_out" }));
                toast("Signed out of BBC Sounds");
              } finally {
                button.disabled = false;
              }
            }) }, "Sign out") : null,
          h("button", { class: "btn quiet", type: "button", onclick: act(async () => {
            if (await ask(`Remove ${plugin.name}?`)) await update(await pluginChange(plugin, { action: "remove" }));
          }) }, "Remove"),
        ] : install));
    };
    // Plugins that bring things to listen to, then ones that look up
    // information about the library (with who is asked for what).
    const listening = matching.filter((p) => !p.provides?.length);
    const info = matching.filter((p) => p.provides?.length);
    fill(entries,
      listening.length ? [h("h3", { class: "plugin-group" }, "Things to listen to"), h("div", { class: "plugin-list" }, listening.map(card))] : null,
      info.length ? [h("h3", { class: "plugin-group" }, "Information about your music"),
        h("p", { class: "muted" }, "Lyrics, covers, genres, introductions and suggestions. Tags and files in your music folders always come first."),
        h("div", { class: "plugin-list" }, info.map(card))] : null,
      !matching.length ? empty(term ? "No plugins match this search" : tab === "installed" ? "No plugins installed" : "Every plugin is installed",
        term ? "Try a different name." : tab === "installed" ? "Choose Not installed to see what's available." : "") : null,
      info.length && !term ? h("p", { class: "muted plugin-lookup-note" }, "Which of these are asked for each kind of information, and in what order, is set in ",
        h("a", { href: "#/settings/library" }, "Library → Where Trill looks things up"), ".") : null);
  }
  draw();
  return h("section", {}, h("div", { class: "head plugin-head" }, h("h2", {}, "Plugins"),
    h("div", { class: "seg", role: "group", "aria-label": "Show plugins" }, tabs), search), entries);
}

// Library settings, saved into the config file. Settings fixed by a
// command-line flag show read-only; ones Trill only reads at start say so,
// with a restart that waits for bedtime stories to finish.
const LIBRARY_FIELDS = [
  ["library.music_dirs", "Music folders", "list", "One folder per line."],
  ["library.audiobook_dirs", "Audiobook folders", "list", "One folder per line."],
  ["library.classical_dirs", "Classical folders", "list", "A library of its own, kept out of Music. One folder per line."],
  ["library.watch", "Watch for changes", "bool", "Pick up new and changed files as soon as they appear."],
  ["library.intake", "Automatic imports", "bool", "Import releases dropped into the incoming folders."],
  ["library.music_inbox", "Incoming music", "path", "Blank: an incoming folder inside each music folder."],
  ["library.audiobook_inbox", "Incoming audiobooks", "path", "Blank: an incoming folder inside each audiobook folder."],
  ["library.deleted_albums_dir", "Removed albums", "path", "Where albums go when they're removed. Trill never empties it."],
  ["library.artwork_cache_dir", "Artwork cache", "path", "Downloaded covers and photos."],
  ["lyrics.cache_dir", "Lyrics for radio songs", "path", "Lyrics looked up for songs on the radio."],
  ["lyrics.explicit_words", "Explicit words", "words", "One word or phrase per line. Songs whose lyrics use one count as explicit. Applies straight away."],
];
// The note under a settings card when saved settings wait for a restart.
function restartNote(data, redraw) {
  return data.restart_pending ? h("div", { class: "card rules restart-note", role: "status" },
    h("span", {}, data.restart_waiting
      ? `Trill will restart when ${(data.bedtime_playing || []).join(" and ") || "it's free"} finish${(data.bedtime_playing || []).length === 1 ? "es" : ""} the bedtime story.`
      : "Some saved settings take effect when Trill restarts."),
    h("span", { class: "grow" }),
    data.restart_waiting ? null : h("button", { class: "btn", type: "button", onclick: act(async () => {
      const busy = data.bedtime_playing || [];
      if (!await ask(busy.length ? `${busy.join(" and ")} ${busy.length === 1 ? "is" : "are"} playing a bedtime story. Restart once ${busy.length === 1 ? "it finishes" : "they finish"}?` : "Restart Trill now? Players pause for a few seconds and carry on.")) return;
      const r = await api("POST", "/api/restart", {});
      if (!r.ok) throw new Error(r.error || "Couldn't restart");
      toast(r.message);
      if (r.waiting_for?.length) { data.restart_waiting = true; redraw(); } else setTimeout(() => location.reload(), 6000);
    }) }, "Restart now")) : null;
}
async function discoveryCard() {
  const path = "/api/settings/casting";
  const card = h("section", { class: "card library-settings" });
  let data = await api("GET", path);
  const draw = () => {
    const options = [["cast.ariacast_players", "AriaCast"], ["cast.airplay_players", "AirPlay"], ["cast.enabled", "Chromecast"]];
    const values = Object.fromEntries(data.settings.map(s => [s.key, s.value]));
    const form = h("form", { onsubmit: act(async event => {
      event.preventDefault();
      const set = {};
      for (const [key] of options) {
        const checked = form.elements.namedItem(key).checked;
        if (checked !== values[key]) set[key] = checked;
      }
      if (!Object.keys(set).length) return toast("Nothing changed");
      const result = await api("PUT", path, { set });
      if (!result.ok) throw new Error(result.error || "Couldn’t save discovery settings");
      data = result;
      draw();
      toast("Discovery settings saved");
    }) },
      h("div", { class: "field" }, h("span", {}, "Find network speakers", h("small", {}, "Experimental. Each speaker plays independently.")),
        h("div", { class: "bar-row", style: "flex-wrap:wrap" },
          options.map(([key, label]) => h("label", { class: "switch" }, h("input", { type: "checkbox", name: key, checked: values[key] }), label)),
          h("label", { class: "switch muted" }, h("input", { type: "checkbox", disabled: true }), "UPnP (not yet supported)"))),
      h("div", { class: "bar-row library-settings-save" }, h("span", { class: "muted" }, "Discovery changes apply after a restart."), h("span", { class: "grow" }), h("button", { class: "btn", type: "submit" }, "Save")));
    fill(card, h("h2", {}, "Discovery"), restartNote(data, draw), data.file ? form : h("p", {}, "Start Trill with --config <file> to edit discovery settings."));
  };
  draw();
  return card;
}

async function librarySettingsCard() {
  const card = h("section", { class: "card library-settings" });
  let data = await api("GET", "/api/settings/library");
  const draw = () => {
    const by = Object.fromEntries((data.settings || []).map((s) => [s.key, s]));
    const form = h("form", { onsubmit: act(async (e) => {
      e.preventDefault();
      const set = {};
      for (const [key, , type] of LIBRARY_FIELDS) {
        const s = by[key], el = form.elements[key];
        if (!s || s.set_by || !el) continue;
        const v = type === "bool" ? el.checked : type === "path" ? (el.value.trim() || null) : el.value.split("\n").map((l) => l.trim()).filter(Boolean);
        if (JSON.stringify(v) !== JSON.stringify(s.value ?? null)) set[key] = v;
      }
      if (!Object.keys(set).length) { toast("Nothing changed"); return; }
      const r = await api("PUT", "/api/settings/library", { set });
      if (!r.ok) throw new Error(r.error || "Couldn't save the settings");
      data = r;
      toast(r.saved?.restart ? "Saved. Takes effect when Trill restarts" : "Saved");
      draw();
    }) },
      LIBRARY_FIELDS.map(([key, label, type, hint]) => {
        const s = by[key];
        if (!s) return null;
        const fixed = !!s.set_by;
        const note = fixed ? `Set by ${s.set_by} when Trill starts.` : hint;
        const waiting = !s.live && JSON.stringify(s.value) !== JSON.stringify(s.running);
        const control = type === "bool"
          ? h("label", { class: "switch" }, h("input", { type: "checkbox", name: key, checked: s.value ? true : null, disabled: fixed ? true : null }), s.value ? "On" : "Off")
          : type === "path"
            ? h("input", { type: "text", name: key, value: s.value || "", placeholder: data.defaults?.[key] || "", disabled: fixed ? true : null, spellcheck: "false" })
            : h("textarea", { name: key, rows: type === "words" ? 4 : Math.max(2, (s.value || []).length + 1), disabled: fixed ? true : null, spellcheck: "false" }, (s.value || []).join("\n"));
        return h("div", { class: "field" }, h("span", {}, label, h("small", {}, note), waiting ? h("small", { class: "warn" }, "Saved; applies after a restart.") : null), control);
      }),
      h("div", { class: "bar-row library-settings-save" },
        h("span", { class: "muted" }, "Saved into ", h("code", {}, data.file || "the config file"), ", keeping its comments."), h("span", { class: "grow" }),
        h("button", { class: "btn", type: "submit" }, "Save")));
    const restart = restartNote(data, draw);
    fill(card, h("h2", {}, "Library settings"), restart, data.file ? form
      : h("p", {}, "Trill was started without --config, so there's no file to save settings in. Start it with --config <file> to edit them here."));
  };
  draw();
  return card;
}

// ---------------------------------------------------------------- agent
// The Ask panel's agent ([assistant] in the config), saved into the file like
// the library settings. The API key is write-only: the server says only
// whether there is one and where it comes from.
const AGENT_BACKENDS = { claude: "Claude Code", codex: "Codex", copilot: "GitHub Copilot CLI", api: "Claude API", off: "Off" };
const AGENT_FIELDS = [
  ["assistant.backend", "Runs with", "choice", "Claude Code, Codex and Copilot run on this computer with their own sign-in, and get only Trill's tools. The Claude API needs a key. Off hides the Ask button."],
  ["assistant.model", "Model", "text", "Blank: the agent's own choice, or claude-opus-5-5 with the API."],
  ["assistant.effort", "Effort", "choice", "How hard the model thinks: the Claude API and Codex, and Copilot when a model is set."],
  ["assistant.command", "Agent command", "text", "Blank or an agent's name: the chosen agent's own command. A full path picks a particular copy."],
];
// ------------------------------------------------------------ announcement settings
async function announceSettingsCard() {
  const card = h("section", { class: "card library-settings announce-settings" });
  let data = await api("GET", "/api/settings/announce");
  let voices = null, problem = "";
  const value = (key) => data.settings.find((s) => s.key === key)?.value;
  const load = async (address) => {
    voices = null; problem = "";
    if (!address) return;
    const r = await api("GET", `/api/settings/announce/voices?piper=${enc(address)}`).catch((e) => ({ error: e.message }));
    if (r.error) problem = r.error; else voices = r.voices;
  };
  const language = (code) => {
    try { return new Intl.DisplayNames(undefined, { type: "language" }).of(code.replace("_", "-")); } catch { return code; }
  };
  const draw = (edited = {}) => {
    const fixed = (key) => data.settings.find((s) => s.key === key)?.set_by;
    const address = h("input", { type: "text", value: edited.piper ?? value("announce.piper") ?? "", placeholder: "127.0.0.1:10200", spellcheck: "false", autocomplete: "off", "aria-label": "Piper address", disabled: !!fixed("announce.piper") });
    const picked = edited.voice ?? value("announce.voice") ?? "";
    const groups = new Map();
    for (const v of voices || []) {
      const name = v.languages.length ? language(v.languages[0]) : "Other";
      groups.set(name, [...(groups.get(name) || []), v]);
    }
    const mine = (navigator.language || "en").split("-")[0];
    const first = (list) => list[0].languages[0]?.startsWith(mine) ? 0 : 1;
    const sorted = [...groups].sort((a, b) => first(a[1]) - first(b[1]) || a[0].localeCompare(b[0]));
    const voice = h("select", { "aria-label": "Voice", disabled: !voices, onchange: () => drawSpeakers() },
      h("option", { value: "" }, "Piper's own choice"),
      picked && !(voices || []).some((v) => v.name === picked) ? h("option", { value: picked, selected: true }, picked) : null,
      sorted.map(([name, list]) => h("optgroup", { label: name }, list.map((v) =>
        h("option", { value: v.name, selected: v.name === picked ? true : null }, `${v.description || v.name}${v.installed ? "" : " (Piper downloads it on first use)"}`)))));
    const speaker = h("select", { "aria-label": "Speaker" });
    const speakerField = h("label", { class: "field" }, h("span", {}, "Speaker"), speaker);
    const drawSpeakers = () => {
      const names = (voices || []).find((v) => v.name === voice.value)?.speakers || [];
      speakerField.hidden = names.length < 2;
      const now = edited.speaker ?? value("announce.speaker") ?? "";
      fill(speaker, h("option", { value: "" }, "The first"), names.map((n) => h("option", { value: n, selected: n === now ? true : null }, n)));
    };
    drawSpeakers();
    const pace = String(edited.speed ?? value("announce.speed") ?? 155);
    const paces = [["120", "Very slow"], ["140", "Slow"], ["155", "Normal"], ["175", "Brisk"], ["200", "Fast"], ["0", "As fast as Piper says it"]];
    if (!paces.some(([v]) => v === pace)) paces.unshift([pace, "Custom"]);
    const speed = h("select", { "aria-label": "Speaking speed", disabled: !!fixed("announce.speed") }, paces.map(([v, name]) =>
      h("option", { value: v, selected: v === pace ? true : null }, v === "0" ? name : `${name} (${v} words a minute)`)));
    const status = h("p", { class: problem ? "warn" : "muted", role: "status" }, problem || (voices ? `Connected: ${voices.length} voices.` : "Enter the address of a Piper server for typed messages. Recorded messages work without it."));
    const sample = h("input", { type: "text", maxlength: 200, value: edited.sample ?? "Dinner's ready. Come and get it!", "aria-label": "Words to try" });
    const chosen = () => ({ piper: address.value.trim(), voice: voice.value, speaker: speakerField.hidden ? "" : speaker.value, speed: Number(speed.value), sample: sample.value });
    const during = (button, job) => act(async () => {
      button.disabled = true;
      try { await job(); } finally { button.disabled = false; }
    });
    const check = h("button", { type: "button", class: "btn quiet" }, "Check");
    check.addEventListener("click", during(check, async () => { const now = chosen(); status.textContent = "Checking…"; await load(now.piper); draw(now); }));
    const listen = h("button", { type: "button", class: "btn quiet", disabled: !voices }, "Listen here");
    listen.addEventListener("click", during(listen, async () => {
      const now = chosen();
      const r = await api("POST", "/api/settings/announce/preview", { piper: now.piper, text: now.sample, voice: now.voice, speaker: now.speaker, speed: now.speed });
      if (r.error) throw new Error(r.error);
      await listenHere.play(r.audio);
    }));
    const save = h("button", { type: "submit", class: "btn" }, "Save");
    const form = h("form", { onsubmit: act(async (e) => {
      e.preventDefault();
      const now = chosen(), set = {};
      const want = { "announce.piper": now.piper || null, "announce.voice": now.voice || null, "announce.speaker": now.speaker || null, "announce.speed": now.speed };
      for (const [key, v] of Object.entries(want)) if (!fixed(key) && v !== (key === "announce.speed" ? value(key) ?? 155 : value(key) || null)) set[key] = v;
      if (!Object.keys(set).length) { toast("Nothing changed"); return; }
      const r = await api("PUT", "/api/settings/announce", { set });
      if (!r.ok) throw new Error(r.error || "Couldn't save the settings");
      data = r;
      if ("announce.piper" in set) await load(now.piper);
      toast("Saved");
      draw({ sample: now.sample });
    }) },
      h("div", { class: "field" }, h("span", {}, "Piper address", h("small", {}, "A Wyoming Piper server, such as the one Home Assistant uses.")), h("div", { class: "bar-row" }, address, check)),
      status,
      h("label", { class: "field" }, h("span", {}, "Voice"), voice), speakerField,
      h("label", { class: "field" }, h("span", {}, "Speaking speed"), speed),
      h("div", { class: "field" }, h("span", {}, "Try it", h("small", {}, "Plays on this device only.")), h("div", { class: "bar-row" }, sample, listen)),
      h("div", { class: "bar-row library-settings-save" }, h("span", { class: "muted" }, "Saved into ", h("code", {}, data.file || "the config file"), "."), h("span", { class: "grow" }), save));
    fill(card, h("h2", {}, "Announcements"),
      h("p", {}, "Send a typed or spoken message, or a sound from the soundboard, to your players from the walkie-talkie button. Music plays on quietly underneath; audiobooks and podcasts pause and carry on. Choose who can in ",
        h("a", { href: "#/settings/security" }, "Security"), ", and how loud on each ", h("a", { href: "#/settings/devices" }, "player"), "."),
      data.file ? form : h("p", {}, "Trill was started without --config, so there's no file to save settings in."));
  };
  await load(value("announce.piper"));
  draw();
  return card;
}

async function agentSettingsCard() {
  const card = h("section", { class: "card library-settings agent-settings" });
  let data = await api("GET", "/api/settings/assistant");
  const save = async (change, message) => {
    const r = await api("PUT", "/api/settings/assistant", change);
    if (!r.ok) throw new Error(r.error || "Couldn't save the settings");
    data = r;
    toast(r.saved?.restart ? `${message}. Takes effect when Trill restarts` : message);
    draw();
  };
  // A bare agent name as the command means the chosen agent's own command.
  const shown = (k, v) => (k === "assistant.command" && AGENT_BACKENDS[v] ? "" : v || "");
  // Agents that run on this computer say whether they were found.
  const agentChoice = (v) => {
    const agent = (data.agents || []).find((a) => a.backend === v);
    return `${AGENT_BACKENDS[v] || v}${agent && !agent.path ? " (not installed)" : ""}`;
  };
  const draw = () => {
    const by = Object.fromEntries((data.settings || []).map((s) => [s.key, s]));
    const key = data.api_key || {};
    const keyFile = key.file ? h("code", { title: key.file }, key.file.split("/").pop()) : null;
    const keyNote = key.source === "file" ? ["A key is saved in ", keyFile, ". Paste a new one to replace it."]
      : key.source === "env" ? "Using the key in ANTHROPIC_API_KEY. Paste one to save it with Trill's settings instead."
      : key.missing_file ? ["No key: ", keyFile, " is missing or empty."]
      : "No key yet. Needed for the Claude API.";
    const form = h("form", { onsubmit: act(async (e) => {
      e.preventDefault();
      const set = {};
      for (const [k] of AGENT_FIELDS) {
        const s = by[k], el = form.elements[k];
        if (!s || s.set_by || !el) continue;
        const v = el.value.trim() || null;
        const was = el.tagName === "SELECT" ? s.value ?? data.defaults?.[k] ?? null : shown(k, s.value) || null;
        if (v !== was) set[k] = v;
      }
      const change = { set };
      const pasted = form.elements.api_key.value.trim();
      if (pasted) change.api_key = pasted;
      if (!Object.keys(set).length && !pasted) { toast("Nothing changed"); return; }
      await save(change, pasted ? "Saved, with the new key" : "Saved");
    }) },
      AGENT_FIELDS.map(([k, label, type, hint]) => {
        const s = by[k];
        if (!s) return null;
        const fixed = !!s.set_by;
        const waiting = !s.live && JSON.stringify(s.value) !== JSON.stringify(s.running);
        const value = s.value ?? data.defaults?.[k] ?? "";
        const control = type === "choice"
          ? h("select", { name: k, disabled: fixed ? true : null }, (data.choices?.[k] || []).map((v) =>
            h("option", { value: v, selected: v === value ? true : null }, k === "assistant.backend" ? agentChoice(v) : v)))
          : h("input", { type: "text", name: k, value: shown(k, s.value), placeholder: k === "assistant.command" ? "The chosen agent's own" : "Default", disabled: fixed ? true : null, spellcheck: "false" });
        return h("div", { class: "field" }, h("span", {}, label, h("small", {}, fixed ? `Set by ${s.set_by} when Trill starts.` : hint),
          waiting ? h("small", { class: "warn" }, "Saved; applies after a restart.") : null), control);
      }),
      h("div", { class: "field" }, h("span", {}, "Claude API key", h("small", {}, keyNote)),
        h("div", { class: "bar-row" },
          h("input", { type: "password", name: "api_key", autocomplete: "off", spellcheck: "false", placeholder: key.source ? "•••••••• (hidden)" : "sk-ant-…", "aria-label": "New Claude API key" }),
          key.file ? h("button", { class: "btn quiet", type: "button", onclick: act(async () => {
            if (!await ask("Forget the saved API key? A key file Trill wrote itself is deleted.")) return;
            await save({ api_key: "" }, "Key removed");
          }) }, "Remove key") : null)),
      h("div", { class: "bar-row library-settings-save" },
        h("span", { class: "muted" }, "Saved into ", h("code", {}, data.file || "the config file"), ", keeping its comments."), h("span", { class: "grow" }),
        h("button", { class: "btn", type: "submit" }, "Save")));
    const status = data.status || {};
    const now = status.ready ? h("p", { class: "muted" }, `Running now: ${AGENT_BACKENDS[status.backend] || status.backend}${status.model ? `, ${status.model}` : ""}${status.command ? ` (${status.command})` : ""}.`)
      : h("p", { class: "warn" }, status.problem || "The agent isn't ready.");
    fill(card, h("h2", {}, "Agent"),
      h("p", {}, "The agent behind the Ask button: it plays music, DJs, gives tours and tidies the library, with admin rights. Outside agents use tokens from ",
        h("code", {}, "agent-tokens"), " instead."),
      now, restartNote(data, draw), data.file ? form
        : h("p", {}, "Trill was started without --config, so there's no file to save settings in. Start it with --config <file> to edit them here."));
  };
  draw();
  return card;
}

async function libraryTab(house) {
  const [scan, intake, catalogue] = await Promise.all([webFetch("/api/scan").then((r) => r.json()), api("GET", "/api/intake").catch(() => null), api("GET", "/api/plugins").catch(() => null)]);
  const reviews = intake?.entries?.filter((entry) => entry.status === "review").length || 0;
  const pending = (intake?.entries?.length || 0) - reviews;
  const importStatus = [pending ? `${pending} pending` : null, reviews ? `${reviews} to review` : null].filter(Boolean).join(" · ") || "No imports waiting.";
  return h("div", {},
    await librarySettingsCard(),
    intake?.enabled ? h("section", { class: "card" }, h("div", { class: "head" }, h("h2", {}, "Imports"),
      h("span", { class: reviews ? "warn" : "muted" }, importStatus), h("span", { class: "grow" }),
      h("a", { href: "#/medic", class: "btn quiet" }, "Open Medic")),
      h("p", {}, "Drop an audiobook or music release into an incoming folder to add it to the library.")) : null,
    h("section", { class: "card" }, h("h2", {}, "Scanning"),
      h("div", { class: "stats", style: "margin:10px 0 14px" }, stat(scan.tracks, "songs"), stat(scan.albums, "albums"), stat(scan.artists, "artists"), stat(scan.audiobooks ?? 0, "audiobooks"), stat(`${(scan.rss_kib / 1024).toFixed(0)} MB`, "server memory")),
      streamerStatus(scan.streamer),
      h("div", { class: "bar-row" },
        scan.running ? h("span", {}, `Scanning: ${scan.phase}, ${scan.read} of ${scan.to_read} files`) : h("span", { class: "muted" }, "Up to date."),
        h("span", { class: "grow" }),
        h("button", { class: "btn quiet", onclick: act(async () => { await api("POST", "/api/scan"); toast("Looking for new and changed files"); setTimeout(route, 1200); }) }, "Scan for changes"),
        h("button", { class: "btn quiet", onclick: act(async () => { if (!await ask("Re-read every file? This takes much longer.")) return; await api("POST", "/api/scan?full=1"); toast("Full rescan started"); }) }, "Full rescan"))),
    catalogue?.data ? dataProvidersCard(catalogue.data, catalogue.plugins || []) : null,
    configCard(house, "Other settings in the file", null, [
      ["Radio delay", (c) => `${c.radio.delay_secs} seconds`, "radio"],
      ["Data", (c) => c.data_dir],
    ]));
}

/** The streaming daemon's link, when one is configured. */
function streamerStatus(st) {
  if (!st?.enabled) return null;
  const text = st.needs_restart ? "Streamer needs a restart (it runs an older version)"
    : st.connected ? `Streamer connected: ${st.players} player${st.players === 1 ? "" : "s"}, ${st.streams} stream${st.streams === 1 ? "" : "s"}`
    : `Streamer not connected${st.error ? `: ${st.error}` : ""}`;
  return h("p", { class: st.connected && !st.needs_restart ? "muted" : "warn" }, text);
}

function intakeReview(entry, refresh) {
  const review = entry.review;
  const book = entry.kind === "Audiobook";
  const field = (label, name, attrs = {}) => h("label", { class: "field" }, h("span", {}, label), h("input", { name, ...attrs }));
  const notes = h("ul", { class: "intake-notes" }, review.issues.map((issue) => h("li", {}, issue)));
  const error = h("p", { class: "rules-error", role: "alert" });
  const form = h("form", { class: "dlg-body", onsubmit: (e) => {
    e.preventDefault();
    const fields = form.elements;
    const minimum_age = book && fields.age.value !== "unrated" ? Number(fields.age.value) : null;
    send({ metadata: {
      title: fields.title.value, artist: fields.artist.value, year: fields.year.value ? Number(fields.year.value) : null,
      narrator: fields.narrator?.value || "", series: fields.series?.value.trim() || "",
      series_part: fields.seriesPart?.value ? Number(fields.seriesPart.value) : null, synopsis: fields.synopsis?.value || "", source_url: fields.source.value || null, minimum_age,
    }, filename_order: fields.filenameOrder?.checked || false, leave_unrated: book && fields.age.value === "unrated" });
  } },
  h("p", { class: "muted intake-path" }, entry.path), notes,
  review.candidates.length ? h("label", { class: "field" }, h("span", {}, "Catalogue suggestions"), h("select", { class: "inp", onchange: (e) => {
    const match = review.candidates[e.target.value];
    if (match) setFields(match);
  } }, h("option", { value: "" }, "Choose a suggestion"), review.candidates.map((match, i) =>
    h("option", { value: String(i) }, [match.title, match.artist, match.year, match.minimum_age != null ? `Ages ${match.minimum_age}+` : null].filter(Boolean).join(" · "))))) : null,
  field("Title", "title", { required: true, maxlength: 1024 }), field(book ? "Author" : "Album artist", "artist", { required: true, maxlength: 1024 }),
  field("Release year", "year", { type: "number", min: 1000, max: 2199 }),
  book ? field("Narrator", "narrator", { maxlength: 2048 }) : null,
  book ? field("Series", "series", { maxlength: 1024 }) : null,
  book ? field("Book number in series", "seriesPart", { type: "number", min: 1, max: 9999 }) : null,
  book ? h("label", { class: "field" }, h("span", {}, "Minimum listening age"), h("select", { name: "age", class: "inp", required: true },
    h("option", { value: "" }, "Choose an age"), h("option", { value: "unrated" }, "Leave unrated"),
    Array.from({ length: 19 }, (_, age) => h("option", { value: String(age) }, age === 0 ? "All ages" : `Ages ${age}+`)))) : null,
  field("Metadata source URL", "source", { type: "url", maxlength: 2048, placeholder: "https://…" }),
  book ? h("label", { class: "field" }, h("span", {}, "Description"), h("textarea", { name: "synopsis", rows: 4, maxlength: 80000 })) : null,
  review.needs_order ? h("label", { class: "switch" }, h("input", { name: "filenameOrder", type: "checkbox", required: true }), "Use filename order for these tracks") : null);
  const approve = h("button", { class: "btn", type: "submit", disabled: !review.can_import }, "Import");
  const retry = h("button", { class: "btn quiet", type: "button", onclick: () => send({ retry: true }) }, "Recheck files and metadata");
  const close = h("button", { class: "btn quiet", type: "button", onclick: () => dlg.close() }, "Cancel");
  const dlg = h("dialog", { class: "dlg dlg-wide intake-review", "aria-labelledby": "import-title" },
    h("div", { class: "dlg-head" }, h("h2", { id: "import-title" }, "Review import")), form,
    h("div", { class: "dlg-foot" }, error, retry, close, approve));
  form.id = "intake-review-form";
  approve.setAttribute("form", form.id);
  function setFields(info) {
    const fields = form.elements;
    fields.title.value = info.title || "";
    fields.artist.value = info.artist || "";
    fields.year.value = info.year ?? "";
    fields.source.value = info.source_url || "";
    if (book) {
      fields.age.value = info.minimum_age ?? "";
      fields.narrator.value = info.narrator || "";
      // Catalogue suggestions don't know the series; keep what the folders said.
      if (info.series) {
        fields.series.value = info.series;
        fields.seriesPart.value = info.series_part ?? "";
      }
      fields.synopsis.value = info.synopsis || "";
    }
  }
  async function send(payload) {
    retry.disabled = approve.disabled = true;
    error.textContent = "";
    try {
      const result = await api("POST", `/api/intake/${enc(entry.id)}`, { revision: entry.revision, ...payload });
      if (!result.ok) throw new Error(result.error || "Couldn’t update the import");
      dlg.close();
      toast(payload.retry ? "Queued for rechecking" : "Queued for import");
      refresh();
    } catch (e) {
      error.textContent = e.message;
    } finally {
      retry.disabled = false;
      approve.disabled = !review.can_import;
    }
  }
  setFields(review.metadata);
  form.addEventListener("input", () => { dlg.dataset.dirty = "1"; });
  dlg.addEventListener("close", () => dlg.remove());
  showDialog(dlg);
}

// Finding cover art runs as a background job on the server; this card
// follows its progress while it's open.
function artworkJob() {
  const box = h("div", {});
  let timer;
  const draw = async () => {
    clearTimeout(timer);
    if (!box.isConnected && box.dataset.drawn) return;
    box.dataset.drawn = "1";
    const st = await webFetch("/api/artwork").then((r) => r.json()).catch(() => null);
    if (!st) return;
    const start = (upgrade) => act(async () => { const r = await api("POST", "/api/artwork", { upgrade }); if (!r.ok) throw new Error(r.error || "Couldn't start"); toast("Looking for artwork"); draw(); });
    const pct = st.total ? Math.round((100 * st.checked) / st.total) : 0;
    const label = { added: "Added", upgraded: "Upgraded", "not found": "Not found", "no bigger art found": "No bigger art found", "couldn't save": "Couldn't save" };
    fill(box,
      h("section", { class: "card" }, h("h2", {}, "Find album artwork"),
        h("p", {}, "Looks up albums and audiobooks that have no cover art, asking the cover providers in the order set in Plugins (Apple's catalogue, then MusicBrainz's Cover Art Archive, to begin with). Covers are saved as cover.jpg in the album's folder, so other apps see them too."),
        h("p", { class: "muted" }, `Upgrading also replaces art smaller than 600 pixels when a cover at least half as big again is found. The old file is kept as cover.previous.jpg. The search is spaced out to be polite to these services, so a big library takes a while; it carries on in the background.`),
        st.running ? h("div", {},
          h("div", { class: "meter-big" }, h("span", { class: "track" }, h("span", { style: `width:${pct}%` })), h("span", {}, `${st.checked} of ${st.total} albums checked`)),
          h("p", { class: "muted" }, `Checking ${st.current || "…"}`),
          h("button", { class: "btn quiet", onclick: act(async () => { await api("DELETE", "/api/artwork"); toast("Stopping"); setTimeout(draw, 800); }) }, "Stop"))
          : h("div", { class: "bar-row" }, h("button", { class: "btn", onclick: start(false) }, "Find missing artwork"), h("button", { class: "btn quiet", onclick: start(true) }, "Find missing and upgrade small artwork")),
        st.started ? h("div", { class: "stats", style: "margin-top:14px" }, stat(st.added, "added"), stat(st.upgraded, "upgraded"), stat(st.not_found, "not found"),
          st.finished && !st.running ? stat(ago(st.finished), "finished") : null) : null),
      st.recent?.length ? h("section", { class: "card" }, h("h2", {}, "Results"),
        h("ul", { class: "list" }, st.recent.slice(0, 100).map((o) => h("li", {}, h("span", { class: "n" }),
          h("a", { class: "main-col", href: `#/album/${o.album_id}` }, h("b", {}, o.album), h("small", {}, [o.artist, o.source, o.size ? `${o.size[0]}×${o.size[1]}` : null, o.previous && o.result === "upgraded" ? `was ${o.previous[0]}×${o.previous[1]}` : null].filter(Boolean).join(", "))),
          h("span", { class: o.result === "added" || o.result === "upgraded" ? "tag" : "muted" }, label[o.result] || o.result), h("span"))))) : null);
    if (st.running) timer = setTimeout(draw, 2000);
  };
  draw();
  return box;
}

// Choose a cover for one album by hand.
const pickCover = (id, after) => act(async () => {
  const d = await api("GET", `/api/albums/${id}/details`);
  if (d.error) throw new Error(d.error);
  coverDialog(id, d.album, after, null, true);
});

const MEDIC_LABEL = { problem: "Needs fixing", tidy: "Worth tidying", info: "For your information" };
// Issues: everything in the library that needs doing, as one dense table.
// The Medic's findings and the imports are rows; each row has its own
// remedy where there is one, and choosing a kind shows its fix for all of
// them and its tools (cover and genre lookups).
const ISSUE_KINDS = {
  unsaved_edits: "Not in the files yet",
  misplaced_book: "Possible audiobook", unknown_release: "Missing album tags", damaged_tags: "Damaged tags", missing_covers: "No cover", missing_genres: "No genre", copies: "Songs in twice",
  unnumbered_discs: "Unnumbered discs", track_numbers: "Track numbers", books_without_year: "No year", bins: "Bin in library",
  empty_folders: "Empty folder", orphan_lyrics: "Lyrics without a song", disk: "Disk space", import: "Import",
};
// Medic is one admin destination for imports, library findings and track jobs.
let medicTimer;
function medicCount(n) {
  for (const a of document.querySelectorAll('a[data-sec="medic"]')) {
    a.hidden = !S.admin;
    const b = $(".medic-count", a);
    b.hidden = !n || !S.admin;
    b.textContent = n > 99 ? "99+" : String(n);
    a.title = n ? `Medic · ${n.toLocaleString()} outstanding` : "Medic";
    a.setAttribute("aria-label", a.title);
  }
}
function medicPoll() {
  clearTimeout(medicTimer);
  if (!S.admin) return medicCount(0);
  if (!document.hidden) api("GET", "/api/medic/count").then((r) => medicCount(r.count || 0)).catch(() => {});
  medicTimer = setTimeout(medicPoll, 20000);
}
async function medicView(tab = "", album) {
  if (!S.admin) return empty("Medic is for admins", "Switch to an admin profile to continue.");
  const page = h("div", { class: "medic-page" });
  const panel = h("div", {}), live = h("div", {}), output = h("div", {});
  // One list of jobs: per-song changes, library findings and imports.
  // "#/medic/scan" (and an album to scan) and "#/medic/<kind>" open it too.
  const policy = tab === "options", scan = !policy, kind = ["", "scan"].includes(tab) ? "" : tab;
  const songs = { rows: [], redraw: null };
  const title = h("div", { class: "head" }, h("h1", {}, "Medic"),
    h("nav", { class: "seg", "aria-label": "Medic" }, [["", "Scan and fix"], ["options", "Options"]].map(([k, label]) =>
      h("a", { href: k ? "#/medic/" + k : "#/medic", "aria-current": (k === "options") === policy ? "page" : null }, label))));
  page.append(title, live, panel);
  let offset = 0, timer, running = false, lastRows;
  const button = (label, fn, cls = "btn quiet") => h("button", { type: "button", class: cls, onclick: act(async (e) => {
    const el = e.currentTarget;
    el.disabled = true;
    try { await fn(); } finally { el.disabled = false; }
  }) }, label);
  const command = async (action, fields = {}) => {
    const r = await api("POST", "/api/medic/jobs", { action, ...fields });
    if (r.error) throw new Error(r.error);
    await refresh();
  };
  function options(d) {
    const p = { ...d.policy, checks: { ...d.policy.checks } };
    const check = (key, label, description) => h("label", { class: "medic-option" },
      h("input", { type: "checkbox", checked: p.checks[key] !== false, onchange: e => { p.checks[key] = e.target.checked; } }),
      h("span", {}, h("b", {}, label), description && h("small", {}, description)));
    const toggle = (key, label, description) => h("label", { class: "medic-option" },
      h("input", { type: "checkbox", checked: p[key], onchange: e => { p[key] = e.target.checked; } }),
      h("span", {}, h("b", {}, label), description && h("small", {}, description)));
    const number = (key, label, max, min = 0) => h("label", { class: "field" }, h("span", {}, label),
      h("input", { type: "number", class: "inp", min, max, required: true, value: p[key], oninput: e => { p[key] = e.target.valueAsNumber; } }));
    const licence = (url, name) => h("a", { href: url, target: "_blank", rel: "noopener" }, name);
    const form = h("form", { class: "medic-form", onsubmit: act(async (e) => {
      e.preventDefault();
      await command("save", { policy: p });
      toast("Medic options saved");
    }) },
      h("section", { class: "card" }, h("h2", {}, "Music library"),
        toggle("repair", "Repair missing tags", "Check track order and identity. Review uncertain matches before applying them."),
        toggle("genres", "Suggest genres by track", "Preview replacements for existing tracks. New imports use the suggested genre automatically when Include new music is on."),
        toggle("analysis", "Analyse audio", "Measure energy, mood and other features for DJ. Requires the MTG pack."),
        toggle("incoming", "Include new music", "Automatically write the enabled changes, including genre replacements, to inbox imports and new files added directly to Music. Existing library scans still show a preview.")),
      h("section", { class: "card" }, h("h2", {}, "Library checks"),
        h("p", { class: "muted" }, "Each scan runs these, and Trill checks again after the library changes. A check that's off finds nothing."),
        check("missing_covers", "Missing covers", "Look them up and save cover.jpg in the album folder. Albums still without one are listed."),
        check("missing_genres", "Albums without a genre"),
        check("unknown_release", "Music without album tags"),
        check("damaged_tags", "Damaged tags", "MP3Gain tags that stop Trill writing to the file."),
        check("copies", "Songs in twice"),
        check("unnumbered_discs", "Unnumbered discs", "Propose disc numbers from file names such as CD2."),
        check("track_numbers", "Track number clashes"),
        check("misplaced_book", "Audiobooks in Music"),
        check("books_without_year", "Audiobooks without a year"),
        check("bins", "Bins inside the library"),
        check("empty_folders", "Empty folders"),
        check("orphan_lyrics", "Lyrics files without songs"),
        check("disk", "Disk nearly full"),
        check("imports", "Imports waiting for review")),
      h("section", { class: "card" }, h("h2", {}, "Sources and permissions"),
        toggle("mtg", "I accept the MTG model terms for non-commercial use", ["Downloaded separately. Audio stays local. ", licence("https://essentia.upf.edu/models.html", "MTG models"), " · ", licence("https://creativecommons.org/licenses/by-nc-sa/4.0/", "CC BY-NC-SA 4.0")]),
        toggle("musicbrainz", "Look up recordings on MusicBrainz", "Sends identifiers or artist and album searches."),
        toggle("mb_genres", "Use MusicBrainz genre votes for non-commercial use", ["Requires MusicBrainz lookups. ", licence("https://musicbrainz.org/doc/About/Data_License", "Supplementary data · CC BY-NC-SA 3.0")]),
        toggle("fingerprints", "Identify missing credits with AcoustID", ["Send fingerprints and duration for unresolved tracks. Requires fpcalc and keys. ", licence("https://acoustid.org/webservice", "Non-commercial service terms")]),
        h("p", { class: "muted" }, d.runtime ? "ONNX Runtime available" : "Install ONNX Runtime 1.22 or later on the server for analysis."),
        button(d.models ? "Check model pack" : "Save and download models", async () => {
          if (!p.mtg) throw new Error("Accept the MTG terms first.");
          await command("save", { policy: p }); await command("models");
        })),
      h("section", { class: "card" }, h("h2", {}, "Writing tags"),
        toggle("backup", "Keep originals for undo", "Store a hidden backup beside each changed file. Allow space for the original and the new file."),
        h("label", { class: "field" }, h("span", {}, "Verify before replacing"),
          h("select", { class: "inp", onchange: e => { p.verify = e.target.value; } },
            [["tags", "Tags"], ["audio", "Tags and decoded audio"], ["none", "None · faster"]].map(([value, label]) => h("option", { value, selected: p.verify === value }, label)))),
        h("p", { class: "muted" }, "Without backups, file changes cannot be undone here. Audio verification decodes both copies.")),
      h("section", { class: "card" }, h("h2", {}, "Background work"),
        number("writers", "Concurrent jobs", 16, 1), number("mib_s", "Copy speed target · MiB/s", 4096), number("files_min", "Files per minute", 60000),
        h("p", { class: "muted" }, "Set a rate to 0 for no limit. Online services have their own limits.")),
      h("div", { class: "head" }, h("button", { class: "btn", type: "submit" }, "Save options"), h("a", { href: "#/medic" }, "Scan and fix")));
    return form;
  }
  const SONG = { review: ["Needs review", "problem"], failed: ["Failed", "problem"], ready: ["Ready to write", "tidy"],
    accepted: ["In use in Trill", "tidy"], deferred: ["Waiting", "info"], done: ["Written", "info"] };
  function songRow(r) {
    const p = r.patch || {}, fields = { id: r.id, revision: r.revision };
    const doOne = (action, extra = {}) => command(action, { ...fields, ...extra });
    const changes = [["Title", p.title], ["Artist", p.artist], ["Album", p.album], ["Disc", p.disc], ["Track", p.track],
      ["Genre", p.genre || p.suggestion], ["Energy", p.analysis?.energy?.toFixed(2)], ["Mood", p.analysis?.moods?.join(", ")]].filter(([, val]) => val);
    const parts = r.path.split("/");
    const [label, severity] = SONG[r.status] || [r.status, "tidy"];
    return { kind: "song_" + r.status, label, severity, item: parts.at(-1), title: r.path, key: `song:${r.id}:${r.revision}`,
      note: [parts.slice(-3, -1).join(" / "),
        p.before?.length && (p.genre || p.suggestion) ? "Current genres · " + p.before.join(", ") : null,
        ...changes.map(([key, val]) => key + " · " + val),
        r.reason, ...(p.evidence || [])].filter(Boolean).join(" · "),
      fix: h("div", { class: "bar-row" },
        r.status === "review" && p.suggestion && button("Use genre", () => doOne("approve", { genre: true }), "mini"),
        r.status === "review" && (p.analysis || changes.some(([k]) => k !== "Genre") || p.genre) && button(p.suggestion ? "Keep genre, approve rest" : "Approve", () => doOne("approve"), "mini"),
        ["ready", "accepted"].includes(r.status) && button("Write file", async () => await ask("Write these changes to this file? Check your backup settings in Medic first.") && doOne("write", { confirm: true }), "mini"),
        r.status === "ready" && button("Use in Trill", () => doOne("accept"), "mini"),
        r.status === "accepted" && button("Remove layer", () => doOne("remove"), "mini"),
        r.status === "failed" && button("Retry", () => doOne("retry"), "mini"),
        r.status === "done" && r.backup && button("Undo", async () => await ask("Restore the original file?") && doOne("undo"), "mini"),
        ["review", "deferred", "ready", "failed"].includes(r.status) && button("Keep current", () => doOne("keep"), "mini")) };
  }
  function render(d) {
    medicCount(d.badge);
    const c = d.counts, n = Object.values(c).reduce((a, b) => a + b, 0);
    const left = ["write", "accept", "undo", "remove", "publishing", "pending", "deferred"].reduce((a, k) => a + (c[k] || 0), 0);
    const state = d.paused ? "Paused" : d.installing ? "Downloading models" : d.running ? "Working" : left ? "Waiting" : "Idle";
    const ready = c.ready || 0, writable = ready + (c.accepted || 0);
    const target = album && /^\d+$/.test(album) ? Number(album) : null;
    fill(live, h("section", { class: "card medic-overview" },
      h("div", { class: "head" }, h("strong", {}, state), h("span", { class: "muted" }, n ? `${n - left} of ${n} processed · ${d.rate} in the last minute` : "No scan and fix jobs yet"),
        h("span", { class: "grow" }), (left || d.paused || d.running) ? button(d.paused ? "Resume" : "Pause", () => command(d.paused ? "resume" : "pause")) : null,
        (c.pending || c.deferred) ? button("Abandon", async () => {
          const n = (c.pending || 0) + (c.deferred || 0);
          if (!await ask(`Abandon this scan? ${n.toLocaleString()} songs not yet looked at leave the queue. Reviews, ready changes and approved writes stay.`)) return;
          const r = await api("POST", "/api/medic/jobs", { action: "abandon" });
          if (r.error) throw new Error(r.error);
          toast(`Abandoned ${r.abandoned.toLocaleString()} songs`);
          await refresh();
        }) : null,
        scan && button(target ? "Start album scan" : "Start scan", () => command("scan", { album: target }), "btn")),
      scan && (writable || c.failed || c.deferred) ? h("div", { class: "bar-row" },
        ready > 0 && button(`Use ${ready} in Trill`, () => command("accept", { count: ready })),
        writable > 0 && button(`Write ${writable} files`, async () => await ask(`Write all ${writable} approved changes to music files? ${d.policy.backup ? "Originals will be retained." : "There will be no backups."}`) && command("write", { confirm: true, count: writable, backup: d.policy.backup })),
        (c.failed || c.deferred) ? button("Retry outstanding", () => command("retry")) : null) : null,
      n && left ? h("progress", { max: n, value: n - left }) : null,
      h("div", { class: "medic-counts" }, Object.entries(c).map(([k, v]) => h("span", {}, h("b", {}, v.toLocaleString()), " ", k))),
      n ? h("small", {class:"muted"}, `Server ${Math.round(d.rss_kib / 1024)} MiB · ${(d.written_bytes_min / 62914560).toFixed(1)} MiB/s of music · ${(d.planned_bytes / 1048576).toFixed(1)} MiB queued or eligible`) : null,
      d.retry ? h("small", {}, "Next catalogue retry " + new Date(d.retry * 1000).toLocaleString()) : null,
      d.error ? h("p", { class: "err" }, d.error) : null));
    if (!scan) return;
    const key = JSON.stringify([d.rows, offset]);
    if (lastRows !== key) {
      lastRows = key;
      songs.rows = d.rows.slice(0, 50).map(songRow);
      songs.checks = d.policy.checks;
      songs.redraw?.();
      fill(output, h("div", { class: "head" }, offset > 0 && button("Previous", () => { offset -= 50; return refresh(); }),
          d.rows.length > 50 && button("Next", () => { offset += 50; return refresh(); })));
    }
  }
  async function refresh() {
    clearTimeout(timer);
    if (running || !S.admin) return;
    running = true;
    try {
      const d = await api("GET", "/api/medic/jobs?offset=" + offset);
      if (!d.policy) throw new Error(d.error || "Medic unavailable");
      render(d);
      return d;
    } finally {
      running = false;
      timer = setTimeout(() => { if (page.isConnected) refresh().catch(() => {}); }, 5000);
    }
  }
  const d = await refresh();
  if (policy) panel.append(options(d));
  else panel.append(issuesTab(kind, songs), output);
  return page;
}

const IMPORT_STATES = { paused: "Medic paused", deferred: "Waiting for catalogue retry", analysing: "Analysing music", settling: "Waiting for files to finish", researching: "Checking metadata", queued: "Queued", importing: "Importing", review: "Needs review" };
function issuesTab(initialKind = "", songs = { rows: [] }) {
  const box = h("div", { class: "issues" });
  const tools = h("div", {});
  const table = h("div", { class: "card issues-table-wrap" });
  box.append(tools, table);
  const art = artworkJob(), genres = genresTab();
  const search = h("input", { class: "inp", type: "search", placeholder: "Find", "aria-label": "Find an issue", oninput: () => drawTable() });
  let medic = null, intake = null, unsaved = [], kind = initialKind, everything = false, timer;
  const kindLabel = (f) => ISSUE_KINDS[f.id] || f.title.replace(/^\d+\s+/, "").split(" · ")[0];
  const rowsFor = () => {
    const rows = [...songs.rows];
    for (const f of unsaved) rows.push({ kind: "unsaved_edits", label: ISSUE_KINDS.unsaved_edits, severity: "problem", item: f.title, note: unsavedText(f),
      album: f.album_id, book: f.book, path: f.album_id == null ? f.paths[0] : undefined, fix: unsavedButtons(f, () => refresh(true)) });
    for (const f of medic?.report?.findings || []) {
      if (f.id === "imports") continue; // the imports themselves are rows
      if (songs.checks?.[f.id] === false) continue; // switched off since the last check
      const base = { kind: f.id, label: kindLabel(f), severity: f.severity, finding: f };
      if (!f.items.length) rows.push({ ...base, item: f.title, note: f.explain });
      for (const i of f.items) rows.push({ ...base, item: i.label, note: i.note, album: i.album_id, book: i.book, path: i.path });
      if (f.total > f.items.length) rows.push({ ...base, item: `${f.total - f.items.length} more not listed`, more: true });
    }
    const imports = songs.checks?.imports !== false;
    for (const inbox of imports ? intake?.inboxes || [] : []) {
      if (inbox.error) rows.push({ kind: "import", label: "Import", severity: "problem", item: inbox.path, note: inbox.error });
    }
    for (const e of imports ? intake?.entries || [] : []) {
      const review = e.status === "review";
      rows.push({ kind: "import", label: "Import", severity: "tidy", entry: e,
        item: e.review?.metadata?.title || e.path.split("/").at(-1),
        note: [IMPORT_STATES[e.status] || e.status, e.review?.issues?.[0], e.kind === "Audiobook" ? "Audiobook" : "Music"].filter(Boolean).join(" · ") });
    }
    return rows;
  };
  const remedy = (r) => {
    if (r.fix) return r.fix;
    if (r.entry?.status === "review") return h("button", { class: "mini", type: "button", onclick: () => intakeReview(r.entry, refresh) }, "Review");
    if (r.kind === "missing_covers" && r.album) return h("button", { class: "mini", type: "button", onclick: pickCover(r.album, () => refresh(true)) }, "Choose cover");
    if (r.kind === "unknown_release" && r.album) return h("div", { class: "bar-row" },
      h("button", { class: "mini", type: "button", onclick: act(() => identifyAlbum(r.album, () => refresh(true))) }, "Identify by audio"),
      h("button", { class: "mini", type: "button", onclick: act(() => fileSingletons(r.album, async () => { await api("POST", "/api/medic"); await refresh(true); })) }, "File as singletons…"));
    return inPlace(r);
  };
  // Every other row is fixed here: an action for just that item, or the
  // album or book editor in a dialog. Nothing leaves the page.
  const fixed = new Set();
  const rowKey = (r) => r.key || `${r.kind}:${r.album ?? r.path ?? r.item}`;
  let fixedFor = null;
  const done = (r) => { fixedFor = medic?.report?.at; fixed.add(rowKey(r)); drawTable(); };
  const recheck = async () => { await api("POST", "/api/medic"); await refresh(true); };
  const one = (r, label, action, question) => h("button", { class: "mini", type: "button", onclick: act(async (e) => {
    const b = e.currentTarget;
    if (question && !await ask(question)) return;
    b.disabled = true; b.textContent = "Working…";
    const where = r.album != null ? `album=${r.album}` : `path=${enc(r.path || "")}`;
    const res = await api("POST", `/api/medic/fix/${action}?${where}`).catch((err) => ({ error: err.message }));
    if (!res.ok) { b.disabled = false; b.textContent = label; throw new Error(res.error || "That didn't work"); }
    toast(res.message); done(r); refresh(true);
  }) }, label);
  const editor = (r, label = "Edit…") => h("button", { class: "mini", type: "button", onclick: act(() => editAlbum(r.album, async () => { done(r); await recheck(); })) }, label);
  const inPlace = (r) => {
    if (r.more) return null;
    const album = r.album != null && r.path == null;
    switch (r.kind) {
      case "damaged_tags": return album ? one(r, "Repair", "repair_tags") : null;
      case "copies": return album ? h("span", { class: "bar-row" }, one(r, "Move copies away", "move_copies", `Move the copies on ${r.item} to the removed-albums folder?`), editor(r)) : null;
      case "unnumbered_discs": return album ? h("span", { class: "bar-row" }, one(r, "Number discs", "number_discs"), editor(r)) : null;
      case "bins": return r.path ? one(r, "Move away", "move_bins", `Move ${r.item} to the removed-albums folder?`) : null;
      case "empty_folders": return r.path ? one(r, "Remove", "remove_empty") : null;
      case "orphan_lyrics": return r.path ? one(r, "Move away", "move_orphans") : null;
      case "track_numbers": return r.album != null ? editor(r, "Fix numbers…") : null;
      case "missing_genres": return r.album != null ? editor(r, "Add genre…") : null;
      case "books_without_year": return r.album != null ? editor(r, "Add year…") : null;
      default: return r.album != null ? editor(r) : null;
    }
  };
  const fix = (a) => h("button", { class: "btn", type: "button", onclick: act(async (e) => {
    const b = e.currentTarget;
    if (a.confirm && !await ask(a.confirm)) return;
    b.disabled = true; b.textContent = "Working…";
    const r = await api("POST", `/api/medic/fix/${a.id}`);
    if (!r.ok) throw new Error(r.error || "That didn't work");
    toast(r.message); refresh(true);
  }) }, a.label);
  function drawTable() {
    const all = rowsFor();
    const open = all.filter((r) => everything || r.severity !== "info");
    const counts = new Map();
    for (const r of open) counts.set(r.kind, { label: r.label, n: (counts.get(r.kind)?.n || 0) + (r.more ? r.finding.total - r.finding.items.length : 1) });
    if (medic?.report && kind && !counts.has(kind)) kind = "";
    const term = search.value.trim().toLowerCase();
    const shown = open.filter((r) => !fixed.has(rowKey(r))).filter((r) => (!kind || r.kind === kind) && (!term || `${r.label} ${r.item} ${r.note || ""}`.toLowerCase().includes(term)));
    const chip = (id, label, n) => h("button", { class: "chip", type: "button", "aria-pressed": String(kind === id), onclick: () => { kind = id; drawTable(); } }, label, n != null ? h("small", {}, ` ${n}`) : null);
    const finding = kind && (medic?.report?.findings || []).find((f) => f.id === kind);
    fill(tools, finding && (finding.actions.length || ["missing_covers", "missing_genres"].includes(kind) || finding.explain) ? h("section", { class: "card issues-kind" },
      h("div", { class: "head" }, h("p", {}, finding.explain), h("span", { class: "grow" }), finding.actions.map(fix)),
      kind === "missing_covers" ? art : null,
      kind === "missing_genres" ? h("details", { class: "medic-embed" }, h("summary", {}, "Look up genres and review suggestions"), genres) : null) : null);
    fill(table,
      h("div", { class: "issues-bar" },
        h("div", { class: "chips" }, chip("", "All", open.reduce((n, r) => n + (r.more ? r.finding.total - r.finding.items.length : 1), 0)), [...counts].map(([id, c]) => chip(id, c.label, c.n))),
        h("span", { class: "grow" }),
        h("label", { class: "switch" }, h("input", { type: "checkbox", checked: everything ? true : null, onchange: (e) => { everything = e.target.checked; drawTable(); } }), "Show imports in progress and notes"),
        search),
      shown.length ? h("table", { class: "issues-table" }, h("tbody", {}, shown.map((r) => h("tr", { class: r.severity },
        h("td", { class: "sev", title: MEDIC_LABEL[r.severity] || "" }, h("span", { class: "dot" })),
        h("td", { class: "kind" }, r.label),
        h("td", { class: "what" }, r.album && !r.more ? h("a", { href: `#/${r.book ? "book" : "album"}/${r.album}` }, r.item) : h("span", { class: r.more ? "muted" : "path", title: r.title || null }, r.item),
          r.note ? h("small", {}, r.note) : null),
        h("td", { class: "fix" }, remedy(r))))))
        : h("p", { class: "muted issues-empty" }, !medic?.report ? "Looking over the library for the first time…" : term ? "Nothing matches." : "Nothing needs doing."));
  }
  let shownKey = null;
  async function refresh(force) {
    clearTimeout(timer);
    if (box.dataset.drawn && !box.isConnected) return;
    box.dataset.drawn = "1";
    const [m, i, u] = await Promise.all([api("GET", "/api/medic").catch(() => null), api("GET", "/api/intake").catch(() => null), api("GET", "/api/tag-edits").catch(() => null)]);
    if (u?.failed) unsaved = u.failed;
    if (m) {
      medic = m;
    }
    if (i && !i.error) intake = i;
    // Rows fixed here stay hidden until the next check has looked again.
    if (fixed.size && medic?.report?.at !== fixedFor) fixed.clear();
    const key = JSON.stringify([medic?.report?.at, medic?.running, intake?.entries?.map((e) => [e.path, e.status, e.revision]), unsaved.map((f) => [f.album_id, f.paths, f.error])]);
    if (force || key !== shownKey) { shownKey = key; drawTable(); }
    const busy = medic?.running || (intake?.entries || []).some((e) => e.status !== "review");
    timer = setTimeout(() => refresh(false), busy ? 4000 : 20000);
  }
  songs.redraw = () => { if (medic || intake) drawTable(); };
  refresh(true);
  return box;
}

// Genres for albums that have none: a background lookup finds suggestions;
// nothing is written to the files until they're accepted here.
function genresTab() {
  const box = h("div", {});
  const progress = h("section", { class: "card" });
  const results = h("div", {});
  const listCard = h("section", { class: "card" });
  let timer, list = [], shown = new Set(), edits = new Map(), skip = new Set(), writing = false, failed = [];
  // Each album's row and its progress bar, so a write can show where it's got to.
  const rowFor = new Map();
  let writeButton = null, polling = false;
  const picks = () => list.filter((s) => !skip.has(s.album_id)).map((s) => ({ album_id: s.album_id, genre: edits.get(s.album_id) ?? s.genres.join("; "), source: edits.has(s.album_id) ? "" : s.source }));
  // The list only changes when asked, so typing in it isn't interrupted.
  const drawList = (running) => {
    const ticked = list.length - list.filter((s) => skip.has(s.album_id)).length;
    rowFor.clear();
    writeButton = list.length ? h("button", { class: "btn", disabled: writing || !ticked ? true : null, onclick: write }, writing ? "Writing tags…" : `Write ${ticked} to files…`) : null;
    fill(listCard, h("div", { class: "head" }, h("h2", {}, `Suggestions (${list.length})`), h("span", { class: "grow" }), writeButton),
      list.length ? [h("p", { class: "muted" }, "Change a suggestion before writing it (separate genres with ;), or untick albums to leave them as they are. You can write these while the lookup carries on."),
        h("ul", { class: "list genre-list" }, list.map((s) => {
          const bar = h("span", { style: "width:0%" });
          const row = h("li", {},
            h("input", { type: "checkbox", checked: skip.has(s.album_id) ? null : true, "aria-label": `Write genres for ${s.title}`, onchange: (e) => { e.target.checked ? skip.delete(s.album_id) : skip.add(s.album_id); drawList(running); } }),
            h("a", { class: "main-col", href: `#/album/${s.album_id}` }, h("b", {}, s.title), h("small", {}, `${s.artist}, from ${s.source}`)),
            h("input", { class: "inp", value: edits.get(s.album_id) ?? s.genres.join("; "), "aria-label": `Genres for ${s.title}`, oninput: (e) => edits.set(s.album_id, e.target.value) }),
            h("span", { class: "genre-meter", hidden: true }, bar));
          rowFor.set(s.album_id, { row, bar });
          return row;
        }))]
        : h("p", { class: "muted" }, running ? "Suggestions appear here as they're found." : "No suggestions waiting."));
  };
  const drawFailed = () => fill(results, failed.length ? h("section", { class: "card" }, h("h2", {}, "Couldn't write"),
    h("p", { class: "muted" }, "These albums keep their suggestions, so you can try again once the files are fixed."),
    h("ul", { class: "list" }, failed.map((f) => h("li", {}, h("span", { class: "n" }),
      h("span", { class: "main-col" }, h("a", { href: `#/album/${f.album_id}` }, h("b", {}, f.title)), h("small", {}, f.reason)))))) : null);
  const write = act(async () => {
    const chosen = picks().filter((p) => p.genre.trim());
    if (!chosen.length) return;
    if (!await ask(`Write genres into the files of ${chosen.length} album${chosen.length === 1 ? "" : "s"}? This changes the GENRE tag in every song on them.`)) return;
    writing = true; drawList(true);
    follow();
    try {
      const w = await api("POST", "/api/genres/apply", chosen);
      if (!w.ok) throw new Error(w.error || "Couldn't write the genres");
      failed = w.failed || [];
      toast(failed.length ? `Genres written to ${w.files} files; ${failed.length} album${failed.length === 1 ? "" : "s"} couldn't be written` : `Genres written to ${w.files} files`);
      const kept = new Set(failed.map((f) => f.album_id));
      for (const p of chosen) if (!kept.has(p.album_id)) edits.delete(p.album_id);
    } finally { writing = false; drawFailed(); refresh(true); }
  });
  // While genres are being written: a bar fills on the album being written,
  // and albums leave the list once they're done.
  const follow = async () => {
    if (polling) return;
    polling = true;
    try {
      for (;;) {
        const p = await api("GET", "/api/genres/apply").catch(() => null);
        if (!p || !box.isConnected) break;
        for (const id of p.finished || []) {
          const r = rowFor.get(id);
          if (r && !failed.some((f) => f.album_id === id)) { r.row.remove(); rowFor.delete(id); }
        }
        const cur = p.album != null ? rowFor.get(p.album) : null;
        if (cur) {
          cur.bar.parentElement.hidden = false;
          cur.bar.style.width = `${p.files_total ? Math.round((100 * p.files_done) / p.files_total) : 0}%`;
        }
        if (writeButton) writeButton.textContent = !p.running ? "Writing tags…" : p.phase === "rescanning" ? "Updating the library…"
          : `Writing album ${Math.min((p.finished || []).length + 1, p.albums)} of ${p.albums}…`;
        if (!p.running) break;
        await new Promise((r) => setTimeout(r, 800));
      }
    } finally { polling = false; }
  };
  const refresh = async (relist) => {
    clearTimeout(timer);
    if (box.dataset.drawn && !box.isConnected) return;
    box.dataset.drawn = "1";
    const r = await api("GET", "/api/genres/lookup").catch(() => null);
    if (!r) return;
    const st = r.status, fresh = r.suggestions || [];
    const pct = st.total ? Math.round((100 * st.checked) / st.total) : 0;
    const added = fresh.filter((s) => !shown.has(s.album_id)).length;
    if (relist || !list.length) { list = fresh; shown = new Set(fresh.map((s) => s.album_id)); drawList(st.running); }
    fill(progress, h("h2", {}, "Find genres"),
      h("p", {}, "Looks up a genre for every album that has none, asking the genre providers in the order set in Plugins. Each answer is kept as it arrives, so leaving this page, reloading or restarting Trill loses nothing: the lookup carries on in the background. Nothing changes in your files until you write the suggestions below."),
      st.running ? h("div", {},
        h("div", { class: "meter-big" }, h("span", { class: "track" }, h("span", { style: `width:${pct}%` })), h("span", {}, `${st.checked} of ${st.total} albums checked, ${st.found} found`)),
        h("p", { class: "muted" }, `Checking ${st.current || "…"}`),
        h("div", { class: "bar-row" },
          added && !relist ? h("button", { class: "btn", onclick: () => refresh(true) }, `Show ${added} new suggestion${added === 1 ? "" : "s"}`) : null,
          h("button", { class: "btn quiet", onclick: act(async () => { await api("DELETE", "/api/genres/lookup"); toast("Stopped. What was found is kept."); setTimeout(() => refresh(true), 800); }) }, "Stop")))
        : h("div", { class: "bar-row" }, h("button", { class: "btn", onclick: act(async () => {
          const s = await api("POST", "/api/genres/lookup");
          if (!s.ok) throw new Error(s.error || "Couldn't start");
          toast("Looking up genres"); refresh(false);
        }) }, "Look up missing genres")));
    if (!st.running && list.length !== fresh.length && !relist && !writing) { list = fresh; shown = new Set(fresh.map((s) => s.album_id)); drawList(false); }
    if (st.running) timer = setTimeout(() => refresh(false), 3000);
  };
  box.append(progress, results, listCard);
  refresh(true).then(async () => {
    const p = await api("GET", "/api/genres/apply").catch(() => null);
    if (!p?.running) return;
    writing = true; drawList(true);
    await follow();
    writing = false; refresh(true);
  });
  return box;
}

function parentalTab(house) {
  const profiles = Object.entries(house.profiles).sort(([a], [b]) => a.localeCompare(b));
  const rows = profiles.map(([name, profile]) => h("tr", {},
    h("th", { scope: "row" }, name),
    h("td", {}, profile.block_explicit ? "Blocked" : "Allowed"),
    h("td", {}, profile.daily_limit_min == null ? "None" : `${profile.daily_limit_min} min`),
    h("td", {}, h("button", {
      type: "button", class: "btn quiet", "aria-label": `Edit ${name}`,
      onclick: () => profileEditor(house, name),
    }, "Edit"))));
  return h("section", { class: "card rules" },
    h("div", { class: "card-head" }, h("h2", {}, "Rule sets"),
      h("button", { type: "button", class: "btn quiet", onclick: () => profileEditor(house) }, "New rule set")),
    h("p", {}, "Assign rule sets in People or Player Settings."),
    rows.length ? h("table", { class: "rules-table", "aria-label": "Rule sets" },
      h("thead", {}, h("tr", {}, ["Name", "Explicit music", "Daily limit", "Actions"].map((label) => h("th", { scope: "col" }, label)))),
      h("tbody", {}, rows))
      : empty("No rule sets yet", "Choose New rule set to create one."));
}

function securityTab(house) {
  const sec = house.security || {};
  const me = house.me || {};
  const pending = Object.entries(sec.pending_players || {});
  const save = (patch, msg) => act(async () => { const r = await api("PUT", "/api/security", patch); if (r.error) throw new Error(r.error); toast(msg); route(); })();
  const playerAction = (id, what, msg) => act(async () => { const r = await api(what === "dismiss" ? "DELETE" : "POST", what === "dismiss" ? `/api/security/pending/${enc(id)}` : `/api/players/${enc(id)}/${what}`); if (r.error) throw new Error(r.error); toast(msg); route(); })();
  const known = (id) => house.players.find((p) => p.id === id)?.name || id;
  return h("div", {},

    h("section", { class: "card" }, h("h2", {}, "Players"),
      h("div", { class: "field" }, h("span", {}, "New players", h("small", {}, "Players already known keep working.")),
        h("label", { class: "switch" }, h("input", { type: "checkbox", checked: sec.player_approval ? true : null, onchange: (e) => save({ player_approval: e.target.checked }, e.target.checked ? "New players now need approval" : "New players can join freely") }), "Ask before new players can join")),
      pending.length ? h("div", { class: "field" }, h("span", {}, "Waiting for approval"),
        h("ul", { class: "list" }, pending.map(([id, p]) => h("li", {}, h("span", { class: "n" }), h("span", { class: "main-col" }, h("b", {}, p.model || "Player"), h("small", {}, `${id}, ${p.ip}, ${ago(p.seen)}`)),
          h("button", { class: "mini", onclick: () => playerAction(id, "approve", "Approved. It joins next time it connects.") }, "Approve"),
          h("span", { class: "bar-row" }, h("button", { class: "mini", onclick: () => playerAction(id, "block", "Blocked") }, "Block"), h("button", { class: "mini", onclick: () => playerAction(id, "dismiss", "Dismissed") }, "Dismiss")))))) : null,
      h("div", { class: "field" }, h("span", {}, "Blocked players"),
        (sec.blocked_players || []).length ? h("ul", { class: "list" }, sec.blocked_players.map((id) => h("li", {}, h("span", { class: "n" }), h("span", { class: "main-col" }, h("b", {}, known(id)), h("small", {}, id)), h("span"),
          h("button", { class: "mini", onclick: () => playerAction(id, "approve", "Unblocked") }, "Unblock")))) : h("span", { class: "muted" }, "None. Block a player from the list above, or from its settings page."))),
    scrobbleSecurity(house.scrobbling),
    configCard(house, "Network access", "Who can reach this server at all: the web app, Squeezebox apps, players and the command line.", [
      ["Allowed networks", (c) => c.network.allowed_networks.join(", ") || "Everyone"],
      ["Extra host names", (c) => c.network.allowed_hosts.join(", ") || "None. Addresses, localhost and this computer's name work."],
      ["Other web apps", (c) => c.network.allowed_origins.join(", ") || "None"],
    ], "network"));
}

// A parent's one-off "stop playing" timer for the selected player.
function stopTimer(pr, id) {
  const set = (body, msg) => act(async () => {
    // The player whose page this is, not necessarily the one selected.
    const r = await api("POST", `/api/players/${encodeURIComponent(id)}/timer`, body);
    if (r.error) throw new Error(r.error);
    toast(msg); refreshStatus(); route();
  })();
  const keep = h("input", { type: "time", value: "06:00", "aria-label": "Can play again from" });
  const at = h("input", { type: "time", value: "20:00", "aria-label": "Stop at" });
  const timeStyle = "padding:6px 8px;border:1px solid var(--line);border-radius:var(--r-m);background:var(--card)";
  keep.style.cssText = at.style.cssText = timeStyle;
  if (pr.stop_at) {
    return h("div", { class: "field" }, h("span", {}, "Stop playing", h("small", {}, "Set by a parent. The player switches off and stays off until then.")),
      h("div", { class: "bar-row", style: "margin:0" },
        h("span", {}, `${pr.stop_at * 1000 > Date.now() ? `Stops at ${until(pr.stop_at)}` : "Stopped"}, can play again at ${until(pr.resume_at)}`),
        h("button", { class: "btn danger", onclick: () => set({ clear: true }, "Timer cancelled") }, "Cancel timer")));
  }
  return h("div", { class: "field" }, h("span", {}, "Stop playing", h("small", {}, "Fades out and switches the player off. Apps can't cancel it.")),
    h("div", { style: "display:flex;flex-direction:column;gap:8px" },
      h("div", { class: "bar-row", style: "margin:0" },
        [15, 30, 60].map((m) => h("button", { class: "btn quiet", onclick: () => set({ minutes: m, until: keep.value }, `Stops in ${m} minutes`) }, m < 60 ? `In ${m} min` : "In 1 hour")),
        h("span", {}, "or at"), at, h("button", { class: "btn quiet", onclick: () => set({ at: at.value, until: keep.value }, `Stops at ${at.value}`) }, "Set")),
      h("label", { class: "bar-row", style: "margin:0" }, "Keep it off until", keep)));
}


const DAYS = ["M", "T", "W", "T", "F", "S", "S"];

const stat = (v, l) => h("div", { class: "stat" }, h("b", {}, String(v)), h("span", {}, l));

function profileEditor(house, name) {
  const creating = name === undefined;
  const draft = creating ? { block_explicit: true, allow_remote: false } : structuredClone(house.profiles[name]);
  draft.schedule ||= []; draft.blocked_genres ||= []; draft.allowed_genres ||= []; draft.allowed_artists ||= []; draft.blocked_artists ||= [];
  // "Only allow" / "Never allow": a mixed list of artists and tags.
  const ruleList = (artistsKey, tagsKey, emptyText) => {
    const box = h("div", { class: "chips rule-list" });
    const draw = () => box.replaceChildren(
      ...draft[artistsKey].map((a) => h("span", { class: "chip mixed" }, a, h("small", {}, "artist"),
        h("button", { type: "button", "aria-label": `Remove ${a}`, onclick: () => { draft[artistsKey] = draft[artistsKey].filter((x) => x !== a); draw(); } }, svgIcon("close")))),
      ...draft[tagsKey].map((g) => h("span", { class: "chip mixed tag" }, g, h("small", {}, "tag"),
        h("button", { type: "button", "aria-label": `Remove ${g}`, onclick: () => { draft[tagsKey] = draft[tagsKey].filter((x) => x !== g); draw(); } }, svgIcon("close")))),
      !draft[artistsKey].length && !draft[tagsKey].length ? h("span", { class: "muted" }, emptyText) : "",
      h("button", { type: "button", class: "mini", onclick: async () => {
        try {
          const r = await rpc(S.pid, ["artists", 0, 20000, "role_id:ALBUMARTIST"]);
          if (!dlg.open || save.disabled) return;
          const picked = await pickMany("Select artists", (r.artists_loop || []).map((a) => a.artist), draft[artistsKey]);
          if (picked) { draft[artistsKey] = picked; draw(); }
        } catch (e) {
          showError(e.message);
        }
      } }, "Select artists…"),
      h("button", { type: "button", class: "mini", onclick: act(async () => {
        const picked = await pickMany("Select tags", house.genres, draft[tagsKey]);
        if (picked) { draft[tagsKey] = picked; draw(); }
      }) }, "Select tags…"));
    draw();
    return box;
  };
  const winBox = h("div", { class: "windows" });
  const drawWins = () => winBox.replaceChildren(...draft.schedule.map((w, wi) => h("div", { class: "win" },
    h("div", { class: "days", role: "group", "aria-label": "Days" }, DAYS.map((d, di) => { const b = h("button", { type: "button", "aria-pressed": String(!w.days?.length || w.days.includes(di)), "aria-label": ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"][di] }, d); b.onclick = () => { w.days = w.days?.length ? w.days : [0, 1, 2, 3, 4, 5, 6]; const i = w.days.indexOf(di); i >= 0 ? w.days.splice(i, 1) : w.days.push(di); drawWins(); }; return b; })),
    h("input", { type: "time", value: w.start, "aria-label": "From", onchange: (e) => (w.start = e.target.value) }), "to", h("input", { type: "time", value: w.end, "aria-label": "Until", onchange: (e) => (w.end = e.target.value) }),
    h("button", { type: "button", class: "mini", onclick: () => { draft.schedule.splice(wi, 1); drawWins(); } }, "Remove"))),
    h("button", { type: "button", class: "mini", style: "justify-self:start", onclick: () => { draft.schedule.push({ days: [], start: "07:00", end: "19:30" }); drawWins(); } }, draft.schedule.length ? "Add another time" : "Limit listening times"));
  drawWins();
  const maxVol = h("input", { type: "range", min: 5, max: 100, value: draft.max_volume ?? 100, style: "max-width:300px" });
  const maxVolLabel = h("span", { class: "t", style: "color:var(--ink-2)" }, draft.max_volume ? `${draft.max_volume}` : "No limit");
  maxVol.oninput = () => { const v = Number(maxVol.value); draft.max_volume = v >= 100 ? null : v; maxVolLabel.textContent = draft.max_volume ?? "No limit"; };
  const nameInput = h("input", { type: "text", required: true, autofocus: true, value: name ?? "" });
  const bookMode = draft.block_audiobooks ? "none" : draft.all_audiobooks && draft.maximum_book_age == null ? "all" : "age";
  const bookAge = h("input", { class: "inp", type: "number", name: "maximum_book_age", min: 0, max: 18, step: 1,
    value: draft.maximum_book_age ?? "", placeholder: "Use listener age", disabled: bookMode !== "age", "aria-label": "Maximum audiobook age" });
  const ageField = h("label", { class: "switch", hidden: bookMode !== "age" }, "Maximum age", bookAge);
  const form = h("form", { class: "dlg-body", id: "rule-set-form", onsubmit: (e) => {
    e.preventDefault();
    const ruleName = nameInput.value.trim();
    if (!ruleName || (ruleName !== name && Object.hasOwn(house.profiles, ruleName))) {
      showError(ruleName ? "A rule set with that name already exists." : "Enter a name for the rule set.");
      nameInput.focus();
      return;
    }
    const f = form.elements;
    draft.block_explicit = f.explicit.checked; draft.adults_allow_explicit = f.explicit_adults.checked; draft.allow_remote = f.remote.checked;
    draft.allow_podcasts = f.podcasts.checked; draft.block_explicit_podcasts = f.explicit_podcasts.checked;
    draft.daily_limit_min = f.limit.value ? Number(f.limit.value) : null;
    draft.block_audiobooks = f.books.value === "none";
    draft.all_audiobooks = f.books.value === "all";
    draft.maximum_book_age = f.books.value === "age" && bookAge.value !== "" ? Number(bookAge.value) : null;
    draft.power_off = f.poweroff.checked; draft.fade_secs = Number(f.fade.value); draft.lock_settings = f.lock.checked;
    changeProfile("PUT", creating ? ruleName : name, `${creating ? "Created" : "Saved"} ${ruleName}`, {
      ...draft, create_only: creating, rename_to: !creating && ruleName !== name ? ruleName : undefined,
    });
  } },
    h("label", { class: "field" }, h("span", {}, "Name"), nameInput),
    h("div", { class: "field" }, h("span", {}, "Explicit content"), h("label", { class: "switch" }, h("input", { type: "checkbox", name: "explicit", checked: draft.block_explicit ? true : null }), "Block explicit songs (tagged, marked, or with explicit lyrics)"),
      h("label", { class: "switch" }, h("input", { type: "checkbox", name: "explicit_adults", checked: draft.adults_allow_explicit ? true : null }), "Allow them while an adult is in charge"),
      h("small", { class: "muted" }, "When a signed-in adult starts the music from their own device. Ends when someone starts something without signing in, or the player stops or switches off.")),
    h("div", { class: "field" }, h("span", {}, "Only allow", h("small", {}, "Music by any of these artists or with any of these tags. Empty allows everything.")), ruleList("allowed_artists", "allowed_genres", "Everything")),
    h("div", { class: "field" }, h("span", {}, "Never allow", h("small", {}, "Music by any of these artists or with any of these tags.")), ruleList("blocked_artists", "blocked_genres", "Nothing")),
    h("div", { class: "field" }, h("span", {}, "Maximum volume"), h("div", { class: "bar-row", style: "margin:0" }, maxVol, maxVolLabel)),
    h("div", { class: "field" }, h("span", {}, "Listening times", h("small", {}, "Outside these times playback stops and won't start.")), winBox),
    h("label", { class: "field" }, h("span", {}, "Daily limit", h("small", {}, "Minutes per day. Empty for no limit.")), h("input", { type: "number", name: "limit", min: 0, step: 5, value: draft.daily_limit_min ?? "" })),
    h("div", { class: "field" }, h("span", {}, "Audiobooks", h("small", {}, "The lower of the listener’s age and the rule set’s maximum applies. If neither age is set, age-limited rules allow all-ages books.")),
      h("div", { class: "rule-switches" }, h("select", { name: "books", "aria-label": "Audiobook rules", class: "inp", style: "width:auto",
        onchange: (e) => { ageField.hidden = bookAge.disabled = e.target.value !== "age"; } },
        [["age", "Limit by age"], ["all", "All audiobooks"], ["none", "No audiobooks"]].map(([v, l]) => h("option", { value: v, selected: bookMode === v }, l))), ageField)),
    h("div", { class: "field" }, h("span", {}, "Live radio", h("small", {}, "Live stations and other internet streams.")),
      h("label", { class: "switch" }, h("input", { type: "checkbox", name: "remote", checked: draft.allow_remote }), "Allow internet radio")),
    h("div", { class: "field" }, h("span", {}, "Recorded radio", h("small", {}, "Applies to catch-up programmes and podcasts.")),
      h("div", { class: "rule-switches" },
        h("label", { class: "switch" }, h("input", { type: "checkbox", name: "podcasts", checked: draft.allow_podcasts ?? draft.allow_remote }), "Allow recorded programmes"),
        h("label", { class: "switch" }, h("input", { type: "checkbox", name: "explicit_podcasts", checked: draft.block_explicit_podcasts ?? draft.block_explicit }), "Block explicit or advisory-rated recordings"))),
    h("div", { class: "field" }, h("span", {}, "When time is up", h("small", {}, "Applies to listening times, the daily limit and stop timers.")),
      h("div", { style: "display:flex;flex-direction:column;gap:8px" },
        h("label", { class: "switch" }, h("input", { type: "checkbox", name: "poweroff", checked: draft.power_off ? true : null }), "Switch the player off, and keep it off"),
        h("label", { class: "switch" }, "Fade out over", h("select", { name: "fade", style: "width:auto" }, [0, 5, 10, 30, 60].map((s) => h("option", { value: s, selected: (draft.fade_secs || 0) === s ? true : null }, s ? `${s} seconds` : "No fade")))))),
    h("div", { class: "field" }, h("span", {}, "Player settings", h("small", {}, "Then only an admin can rename these players or group them.")),
      h("label", { class: "switch" }, h("input", { type: "checkbox", name: "lock", checked: draft.lock_settings ? true : null }), "Lock renaming and grouping")));
  const error = h("p", { class: "rules-error", role: "alert" });
  const showError = (message) => { error.textContent = message; };
  const save = h("button", { type: "submit", form: form.id, class: "btn" }, creating ? "Create" : "Save");
  const cancel = h("button", { type: "button", class: "btn quiet", onclick: () => dlg.close() }, "Cancel");
  const remove = creating ? null : h("button", { type: "button", class: "btn danger", onclick: async () => {
    if (await ask(`Delete the rule set "${name}"? Players using it become unrestricted.`)) {
      changeProfile("DELETE", name, `Deleted ${name}`);
    }
  } }, "Delete rule set");
  const title = creating ? "New rule set" : `Edit ${name}`;
  const dlg = h("dialog", { class: "dlg dlg-wide rules-dlg", "aria-label": title },
    h("div", { class: "dlg-head" }, h("h2", {}, title)),
    form,
    h("div", { class: "dlg-foot" }, error, remove, cancel, save));
  const buttons = [save, cancel, remove].filter(Boolean);
  async function changeProfile(method, ruleName, message, body) {
    if (save.disabled) return;
    showError("");
    form.inert = true;
    buttons.forEach((button) => { button.disabled = true; });
    try {
      const result = await api(method, `/api/profiles/${enc(ruleName)}`, body);
      if (result.error) throw new Error(result.error);
      dlg.close();
      toast(message);
      route();
    } catch (e) {
      showError(e.message);
    } finally {
      form.inert = false;
      buttons.forEach((button) => { button.disabled = false; });
    }
  }
  dlg.addEventListener("cancel", (e) => { if (save.disabled) e.preventDefault(); });
  // Its buttons (days, artists, tags) change it as much as its boxes do.
  for (const type of ["input", "click"]) form.addEventListener(type, (e) => {
    if (type === "input" || e.target.closest("button")) dlg.dataset.dirty = "1";
  });
  dlg.addEventListener("close", () => dlg.remove());
  showDialog(dlg);
}


// ---------------------------------------------------------------- boot
(async function boot() {
  const openLibrary = async () => {
    if (mobile && !mobile.online) {
      connectEvents();
      S.status = null;
      renderBar();
      await route();
      return;
    }
    // A new install: the setup wizard first (web/setup.js).
    if (!mobile) {
      const setupInfo = () => fetch("/api/setup", { cache: "no-store" }).then((x) => x.json()).catch(() => null);
      let setup = await setupInfo();
      if (setup?.needed && !setup.name) { await whoIsListening(); setup = await setupInfo(); }
      if (setup?.needed && setup.name) await (await import("/ui/setup.js")).runSetup(setup);
    }
    // Everything the first page needs, at once rather than one after another.
    refreshAlbumGuides();
    const players = refreshPlayers();
    const [asked] = await Promise.all([whoIsListening(), refreshPluginNavigation(), players, refreshClassical(), rememberPlayers()]);
    // Someone just signed in: what they may see can differ.
    if (asked) await refreshPlayers();
    // Their preferences: the player to control and the page to open at.
    await loadPrefs();
    const home = S.prefs?.home_player;
    if (home && home !== S.pid && !bedtimeMode.on && !new URLSearchParams(location.search).get("player") && !mobile?.local
      && S.players.some((p) => p.playerid === home)) {
      S.pid = home; store.set("player", home); store.set("player_name", playerName(home));
    }
    if (S.prefs?.start_page && S.prefs.start_page !== "music" && ["", "#", "#/"].includes(location.hash)) {
      history.replaceState(history.state, "", `#/${S.prefs.start_page}`);
      lastHash = location.hash;
    }
    // Resume a browser player after reload only when this device has no player of its own.
    try {
      if (!mobile && S.localPlayer === false && sessionStorage.getItem("playhere")) {
        playHere(true).catch(() => wpLetGo());
      }
    } catch {}
    await Promise.all([refreshStatus(), route()]);
    connectEvents();
  };
  if (mobile) await mobile.init(openLibrary);
  else await openLibrary();
  // Only a safety net now: if the live connection is down, catch up slowly.
  setInterval(() => {
    if (document.hidden || (mobile && !mobile.online)) return;
    if (!S.live) refreshStatus();
    if (!S.live || /^#\/settings\/(devices|players)(\/|$)/.test(location.hash)) refreshPlayers();
  }, 3000);
  // Back from the background: one catch-up, and reconnect the live channel.
  document.addEventListener("visibilitychange", () => {
    // Out of sight on a phone, the channel would only use the battery.
    if (mobile && document.hidden) { events?.close(); S.live = false; }
    if (document.hidden || (mobile && !mobile.online)) return;
    if (!S.live) connectEvents();
    refreshStatus();
  });
})();
