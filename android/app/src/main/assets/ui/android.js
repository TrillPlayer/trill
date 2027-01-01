"use strict";

window.TrillAndroid = (() => {
  let sequence = 0;
  const pending = new Map();
  const native = window.TrillNative;
  native.onmessage = ({ data }) => {
    const reply = JSON.parse(data), request = pending.get(reply.id);
    if (!request) return;
    pending.delete(reply.id);
    clearTimeout(request.timer);
    if (reply.error) request.reject(new Error(reply.error));
    else request.resolve(reply.value);
  };
  function call(action, args = {}, timeout = 25_000) {
    return new Promise((resolve, reject) => {
      const id = ++sequence;
      const timer = setTimeout(() => {
        pending.delete(id);
        reject(new Error("Trill is taking too long to respond"));
      }, timeout);
      pending.set(id, { resolve, reject, timer });
      native.postMessage(JSON.stringify({ id, action, ...args }));
    });
  }

  let context = {}, load, checking = false, pairing = false, local = null;
  let startingPhone = null;
  let mediaPlayer = null;
  let saved = null, search = "", returnTo = null, shelf = null, gettingDownloads = false, gettingPlayback = false;
  const root = document.documentElement;
  async function request(path, options = {}) {
    const body = options.body;
    let binary;
    if (body instanceof Blob) {
      binary = await new Promise((resolve, reject) => {
        const reader = new FileReader();
        reader.onload = () => resolve(String(reader.result).split(",")[1]);
        reader.onerror = reject;
        reader.readAsDataURL(body);
      });
    }
    const { status, body: text } = await call("request", {
      path, method: options.method || "GET", contentType: new Headers(options.headers).get("content-type"),
      body: typeof body === "string" ? body : undefined, binary,
    });
    return new Response([204, 205, 304].includes(status) ? null : text, { status });
  }

  let checkedAt = 0;
  async function checkContext() {
    if (checking || pairing) return;
    checking = true;
    checkedAt = Date.now();
    try {
      const next = await call("context");
      const changed = context.online !== next.online || context.address !== next.address;
      const otherServer = context.address !== next.address;
      if (context.online && !next.online && !location.hash.startsWith("#/downloads")) {
        returnTo = location.hash;
        history.replaceState(null, "", "#/downloads");
      } else if (!context.online && next.online && returnTo) {
        history.replaceState(null, "", returnTo);
        returnTo = null;
      }
      context = next;
      const share = $("#share-phone-audio");
      if (share) {
        share.hidden = !next.sharingAudio && !(next.canShareAudio && next.online);
        const label = next.sharingAudio ? `Stop sharing with ${next.sharingAudio}` : "Share phone audio";
        if (share.textContent !== label) share.textContent = label;
      }
      root.classList.toggle("android-offline", !next.online);
      showDemo();
      if (changed) {
        // Another server means someone else may be signed in there; the same
        // one reached another way (home or the relay) keeps who's listening.
        if (otherServer) S.me = null;
        await load();
      }
    } finally {
      checking = false;
    }
  }

  // The demo has one player and one listener, and pages of its own for what needs a server.
  const DEMO_PAGES = new Set(["home", "music", "mix", "album", "artist", "search", "books", "book", "favourites", "now", "downloads"]);
  const getTrill = () => h("a", { href: "https://trillplayer.com/get/" }, "Set up a Trill server");
  function showDemo() {
    root.classList.toggle("android-demo", !!context.demo);
    const change = $(".android-change-server");
    if (change) change.textContent = context.demo ? "Leave the demo" : "Change server";
  }
  async function connected(next) {
    context = next;
    pairing = false;
    root.classList.remove("android-setup");
    root.classList.toggle("android-offline", !context.online);
    showDemo();
    location.hash = "#/music";
    await load();
  }
  function demoPage(page) {
    if (!context.demo || DEMO_PAGES.has(page)) return null;
    const what = { radio: "Radio and podcasts need", settings: "Settings need" }[page] || "This page needs";
    return h("section", {}, h("div", { class: "head" }, h("h1", {}, page === "radio" ? "Radio" : page === "settings" ? "Settings" : "Trill")),
      empty(`${what} a Trill server`, "The demo has music, audiobooks and downloads."),
      h("div", { class: "bar-row android-demo-links" }, getTrill(),
        h("button", { type: "button", class: "btn quiet", onclick: act(leaveDemo) }, "Leave the demo")));
  }
  async function leaveDemo() {
    context = await call("leaveDemo");
    S.me = null;
    saved = null;
    showDemo();
    setup();
  }

  const privacyLink = () => h("a", { href: "https://trillplayer.com/privacy/" }, "Privacy policy");

  function setup() {
    pairing = true;
    root.classList.add("android-setup");
    const field = h("input", {
      id: "trill-address", class: "inp", name: "address", type: "text", inputmode: "url",
      value: context.address || "", placeholder: "trill.local or 192.168.1.10",
      autocomplete: "url", required: true,
    });
    const error = h("p", { role: "alert", class: "muted", hidden: true });
    const submit = h("button", { class: "btn" }, "Connect");
    const results = h("div", { class: "android-servers" });
    const scanStatus = h("p", { class: "muted", role: "status" });
    const retry = h("button", { class: "btn quiet", type: "button", onclick: scan, hidden: true }, "Scan again");
    async function scan() {
      retry.hidden = true;
      scanStatus.textContent = "Looking for Trill servers on your network…";
      results.replaceChildren();
      try {
        const servers = await call("discover");
        scanStatus.textContent = servers.length ? "Servers on your network" : "No Trill servers found. You can enter an address below.";
        fill(results, servers.map((server) => h("button", { type: "button", class: "android-server", onclick: () => {
          field.value = server.address;
          form.requestSubmit();
        } }, h("b", {}, server.name), h("small", {}, new URL(server.address).host))));
        retry.hidden = servers.length > 0;
      } catch {
        scanStatus.textContent = "Couldn’t scan this network. You can enter an address below.";
        retry.hidden = false;
      }
    }
    const demoStatus = h("p", { class: "muted", role: "status" }, "Download some free music and audiobooks (about 9 MB) to see how Trill works. Everything stays on this phone.");
    const demo = h("button", { type: "button", class: "btn quiet", onclick: async () => {
      if (demo.disabled) return;
      demo.disabled = submit.disabled = true;
      const progress = setInterval(async () => {
        const percent = await call("demoProgress").catch(() => null);
        if (percent != null && demo.disabled) demoStatus.textContent = `Downloading the demo: ${percent}%`;
      }, 400);
      try {
        const next = await call("startDemo", {}, 600_000);
        S.me = null;
        S.pid = next.phoneId;
        store.set("player", next.phoneId);
        await connected(next);
      } catch (e) {
        demoStatus.textContent = e.message;
      } finally {
        clearInterval(progress);
        demo.disabled = submit.disabled = false;
      }
    } }, "Try the demo");
    const form = h("form", { class: "android-connect", onsubmit: async (event) => {
      event.preventDefault();
      if (submit.disabled) return;
      error.hidden = true;
      submit.disabled = true;
      try {
        await connected(await call("connect", { address: field.value.trim() }));
      } catch (e) {
        error.textContent = e.message;
        error.hidden = false;
      } finally {
        submit.disabled = false;
      }
    } },
    h("picture", {}, h("source", { media: "(prefers-color-scheme: dark)", srcset: "/ui/trill-logo-horizontal-dark.svg" }),
      h("img", { src: "/ui/trill-logo-horizontal-light.svg", alt: "Trill" })),
    h("h1", {}, "Connect to Trill"),
    h("p", {}, "This app is a client for the Trill music server. If you don’t have one yet, ",
      h("a", { href: "https://trillplayer.com/get/" }, "set up a Trill server"), " first."),
    scanStatus, results, retry,
    h("label", { for: "trill-address" }, "Server address"),
    field, error, submit,
    context.signedIn ? h("button", { type: "button", class: "btn quiet", onclick: () => {
      pairing = false;
      root.classList.remove("android-setup");
      load().catch((e) => toast(e.message, true));
    } }, "Back") : null,
    h("section", { class: "android-try" }, h("h2", {}, "No server yet?"), demoStatus, demo),
    h("p", { class: "muted" }, privacyLink()));
    fill(view, form);
    scan();
  }

  async function init(onContext) {
    load = onContext;
    root.classList.add("android-app");
    const icon = () => svgIcon("download");
    const downloads = h("a", { class: "native-downloads", href: "#/downloads", "data-sec": "downloads",
      title: "Downloads", "aria-label": "Downloads" }, icon(), h("span", {}, "Downloads"));
    $(".side > .grow").before(downloads);
    $(".tabs").append(downloads.cloneNode(true));
    const foot = h("div", { class: "foot android-foot" });
    $("#picker").append(foot);
    foot.append(h("button", { type: "button", id: "share-phone-audio", class: "linkish", hidden: true,
      onclick: act(async () => {
        closePicker();
        if (context.sharingAudio) {
          await call("stopSharing");
          await checkContext();
        } else {
          await call("shareAudio");
        }
      }) }));
    foot.append(h("a", { href: "#/downloads", onclick: closePicker }, icon(), "Downloads"));
    foot.append(h("button", { type: "button", class: "linkish android-change-server", onclick: () => {
      closePicker();
      if (context.demo) act(leaveDemo)();
      else setup();
    } }, "Change server"));
    foot.append(privacyLink());
    await checkContext();
    await pollPlayback();
    setInterval(() => {
      if (document.hidden) return;
      // While Trill's events are coming in, it's plainly there.
      if (!S.live || pickerOpen() || Date.now() - checkedAt > 19_000) checkContext().catch(() => {});
      if (shelf?.isConnected) refreshShelf().catch(() => {});
    }, 4000);
    setInterval(() => {
      if (document.hidden) return;
      pollPlayback().catch(() => {});
    }, 1000);
    document.addEventListener("visibilitychange", () => {
      if (!document.hidden) checkContext().catch(() => {});
    });
  }

  const isPhone = (id) => !!id && id === context.phoneId;
  function selectMediaPlayer(id) {
    const next = context.online && S.me && id && !isPhone(id) ? id : null;
    if (next === mediaPlayer) return;
    mediaPlayer = next;
    call("selectMediaPlayer", { player: next }).catch(() => {
      if (mediaPlayer === next) mediaPlayer = undefined;
    });
  }
  // The media notification follows the chosen player: selecting it again makes
  // the app look now, so it needn't ask Trill every second.
  function mediaChanged() {
    if (mediaPlayer) call("selectMediaPlayer", { player: mediaPlayer }).catch(() => {});
  }
  const phoneConnected = () => S.players.some((p) => isPhone(p.playerid) && p.connected !== 0);
  async function streamTo(id) {
    if (!isPhone(id) || (!local && phoneConnected())) return;
    startingPhone ??= (async () => {
      await call("startPhone");
      await pollPlayback();
      for (let attempt = 0; attempt < 12; attempt++) {
        await refreshPlayers();
        if (phoneConnected()) return;
        await new Promise((resolve) => setTimeout(resolve, 350));
      }
      throw new Error(`This phone hasn’t connected. If approval is required, approve ${context.phoneName || "it"} in Settings and try again.`);
    })().finally(() => { startingPhone = null; });
    await startingPhone;
  }

  function offlinePicker(picker) {
    $(".who", picker).hidden = true;
    fill($(".picker-players", picker),
      h("div", { class: "pick-row" }, h("b", { class: "android-offline-player" }, "This phone")));
  }

  function downloadButton(kind, itemId, title, compact = false) {
    if (!context.online || !S.me || !Number.isInteger(Number(itemId)) || Number(itemId) <= 0) return null;
    return h("button", {
      type: "button", class: compact ? "mini android-download-icon" : "btn quiet keep-label android-download-button",
      title: `Download ${title || "for offline listening"}`, "aria-label": `Download ${title || "for offline listening"}`,
      onclick: act(async (event) => {
        const button = event.currentTarget;
        button.disabled = true;
        try {
          await call("download", { kind, itemId: Number(itemId) });
          toast("Added to Downloads");
        } finally { button.disabled = false; }
      }),
    }, svgIcon("download"), compact ? null : h("span", {}, "Download"));
  }

  const formatSize = (bytes) => bytes >= 1024 ** 3 ? `${(bytes / 1024 ** 3).toFixed(1)} GB`
    : `${Math.max(1, Math.round(bytes / 1024 ** 2))} MB`;
  const artwork = (id) => `/download-cover?id=${enc(id)}`;
  const shelfButton = (label, action, quiet = false) =>
    h("button", { type: "button", class: quiet ? "btn quiet" : "btn", onclick: act(action) }, label);

  function drawShelf(data) {
    if (!shelf?.isConnected) return;
    const query = search.trim().toLocaleLowerCase();
    const shows = data.items.filter((item) => (context.online || item.ready)
      && (!query || `${item.title} ${item.artist || ""}`.toLocaleLowerCase().includes(query)));
    fill(shelf,
      h("div", { class: "head android-download-head" }, h("h1", {}, "Downloads"),
        context.signedIn ? h("label", { class: "switch" },
          h("input", { type: "checkbox", checked: data.auto, onchange: act(async (e) => {
            await call("downloadAuto", { enabled: e.target.checked });
            await refreshShelf();
          }) }), "Keep my current book downloaded") : null),
      ...data.conflicts.map((book) => h("div", { class: "card android-download-conflict" },
        h("b", {}, `${data.items.find((item) => item.book === book)?.title || "Audiobook"} has a different position at home`),
        h("div", { class: "bar-row" }, ...[["Use phone position", true], ["Use home position", false]].map(([label, keepPhone]) =>
          shelfButton(label, async () => { await call("resolveDownload", { book, keepPhone }); await refreshShelf(); }, !keepPhone))))),
      shows.length ? h("div", { class: "grid android-download-grid" }, shows.map((item) => {
        const play = async () => {
          await call("playDownload", { itemId: item.id });
          await pollPlayback();
          location.hash = "#/now";
        };
        const coverArt = h("img", { src: artwork(item.id), alt: "", loading: "lazy" });
        return h("article", { class: "tile" },
          item.ready ? h("button", { class: "tile-link android-download-art", onclick: act(play), "aria-label": `Play ${item.title}` }, coverArt) : coverArt,
          h("b", {}, item.title), h("small", {}, item.artist || ""),
          h("small", { class: "muted" }, item.ready ? formatSize(item.bytes) : item.error ? "Waiting to retry" : "Downloading…"),
          h("div", { class: "bar-row android-download-actions" },
            item.ready ? shelfButton("Play", play) : null,
            shelfButton("Remove", async () => {
              if (!await ask(`Remove the download of “${item.title}”?`)) return;
              await call("removeDownload", { itemId: item.id });
              await refreshShelf();
              await pollPlayback();
            }, true)));
      })) : empty(query ? "No matching downloads" : "No downloads yet",
        query ? "" : "Download music or audiobooks at home to play them here."));
  }

  async function refreshShelf() {
    if (gettingDownloads || !shelf?.isConnected) return;
    gettingDownloads = true;
    try {
      const data = await call("downloads");
      if (JSON.stringify(data) !== JSON.stringify(saved)) {
        saved = data;
        drawShelf(data);
      }
    } finally { gettingDownloads = false; }
  }

  function paintBar() {
    root.classList.toggle("download-playing", !!local);
    if (!local) return false;
    $("#bar-title").textContent = local.title || "Playing download";
    $("#bar-sub").textContent = local.artist || local.album || "";
    $("#bar-sub").dataset.key = "";
    if ($("#bar-art").getAttribute("src") !== artwork(local.id)) $("#bar-art").src = artwork(local.id);
    $("#bar-time").textContent = `${fmtMs(local.position)} / ${fmtMs(local.duration)}`;
    $("#b-play").setAttribute("aria-label", local.playing ? "Pause" : "Play");
    $("#i-play").innerHTML = ICONS[local.playing ? "pausePlayback" : "play"];
    $("#b-next").hidden = false;
    $("#b-next").disabled = !local.next;
    return true;
  }

  function paintNow() {
    const title = $("[data-local-title]");
    if (!title || !local) return;
    title.textContent = local.title;
    $("[data-local-position]").textContent = `${fmtMs(local.position)} / ${fmtMs(local.duration)}`;
    const slider = $("[data-local-seek]");
    slider.max = String(local.duration);
    if (document.activeElement !== slider) slider.value = String(local.position);
    const toggle = $("[data-local-toggle]");
    toggle.setAttribute("aria-label", local.playing ? "Pause" : "Play");
    toggle.replaceChildren(svgIcon(local.playing ? "pausePlayback" : "play"));
    $("[data-local-previous]").disabled = !local.previous;
    $("[data-local-next]").disabled = !local.next;
  }

  async function pollPlayback() {
    if (gettingPlayback) return;
    gettingPlayback = true;
    try {
      const wasLocal = !!local;
      local = await call("localPlayback");
      if (wasLocal || local) { renderBar(); renderChip(); }
      if (wasLocal !== !!local && location.hash === "#/now") await route();
      else if (wasLocal || local) paintNow();
    } finally { gettingPlayback = false; }
  }

  async function control(control, position) {
    await call("localControl", { control, position });
    await pollPlayback();
  }

  async function render(page) {
    if (!context.address || pairing) return setup();
    root.classList.remove("android-setup");
    if (page === "now" && local) {
      const makeButton = (icon, label, click, extra = {}) =>
        h("button", { type: "button", class: "ico", "aria-label": label, onclick: act(click), ...extra }, svgIcon(icon));
      view.classList.add("now", "now-listening");
      fill(view, h("div", { class: "book-now android-offline-now" },
        h("img", { class: "book-cover android-offline-art", src: artwork(local.id), alt: "" }),
        h("div", { class: "android-offline-controls" },
          h("a", { class: "linkish", href: "#/downloads" }, "Downloads"),
          h("div", { class: "book-identity" }, h("h1", { "data-local-title": true }, local.title),
            h("p", {}, local.artist || local.album || "")),
          h("div", { class: "book-chapter" },
            h("input", { type: "range", min: 0, "aria-label": "Position", "data-local-seek": true,
              onchange: act((e) => control("seek", Number(e.target.value))) }),
            h("div", { class: "book-times", "data-local-position": true })),
          h("div", { class: "book-transport" }, h("div", { class: "buttons" },
            makeButton("previous", "Previous", () => control("previous"), { "data-local-previous": true }),
            makeButton("skip30", "Back 30 seconds", () => control("seek", local.position - 30_000), { class: "ico skip-seconds back" }),
            makeButton("play", "Play", () => control("toggle"), { class: "ico main", "data-local-toggle": true }),
            makeButton("skip30", "Forward 30 seconds", () => control("seek", local.position + 30_000), { class: "ico skip-seconds" }),
            makeButton("nextTrack", "Next", () => control("next"), { "data-local-next": true }))))));
      paintNow();
      return;
    }
    shelf = h("section", {}, h("div", { class: "head" }, h("h1", {}, "Downloads")));
    fill(view, shelf);
    if (saved) drawShelf(saved);
    await refreshShelf();
  }

  function offlineSearch() {
    if (context.online && location.hash !== "#/downloads") return false;
    search = $("#search").value;
    if (!shelf?.isConnected) location.hash = "#/downloads";
    else if (saved) drawShelf(saved);
    return true;
  }

  function back() {
    const modal = [...document.querySelectorAll("dialog[open]")].at(-1);
    if (modal) {
      if (modal.dispatchEvent(new Event("cancel", { cancelable: true }))) modal.close();
      return true;
    }
    const popup = $(":popover-open:not(#toast)");
    if (popup) { popup.hidePopover(); return true; }
    // Bedtime mode has no page to go back to: Back leaves the app, still in it.
    if (root.hasAttribute("data-bedtime")) return false;
    if (pairing && context.signedIn) {
      pairing = false;
      load().catch((e) => toast(e.message, true));
      return true;
    }
    if (location.hash && !["#/music", "#/downloads"].includes(location.hash)) {
      if (history.length > 1) history.back();
      else location.hash = context.online ? "#/music" : "#/downloads";
      return true;
    }
    return false;
  }

  return { get online() { return context.online; }, get demo() { return !!context.demo; }, get local() { return local; }, get phoneId() { return context.phoneId; },
    request, init, setup, render, demoPage, isPhone, streamTo, selectMediaPlayer, mediaChanged,
    setGridFullscreen: (enabled) => {
      if (!enabled) for (const edge of ["top", "right", "bottom"]) root.style.removeProperty(`--grid-cutout-${edge}`);
      call("gridFullscreen", { enabled }).catch(() => {});
    },
    // A dark colour for the edges around the page, or null for the usual ones.
    setDarkBars: (colour) => { call("darkBars", { colour: colour || "" }).catch(() => {}); },
    setGridInsets: (top, right, bottom) => {
      for (const [edge, inset] of Object.entries({ top, right, bottom })) {
        root.style.setProperty(`--grid-cutout-${edge}`, `${inset}px`);
      }
    },
    shareFile: (path, name, title) => call("shareFile", { path, name, title }),
    reconnect: () => { if (load) checkContext().catch(() => {}); },
    volumeKey: (direction) => volumeKey(direction), volumeKeyUp: () => volumeKeyUp(),
    offlineSearch, offlinePicker, downloadButton, paintBar, control, back };
})();
