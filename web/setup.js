// The first-run setup wizard: name the server, add the first admin, bring
// things over from Lyrion if there was one, choose the library folders,
// then finish (Trill restarts itself to start using the folders).
// app.js loads this only while /api/setup says setup is needed.

const h = (tag, attrs = {}, ...kids) => {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs || {})) {
    if (v == null || v === false) continue;
    if (k.startsWith("on")) el.addEventListener(k.slice(2), v);
    else if (k === "class") el.className = v;
    else if (k === "checked" || k === "value") el[k] = v;
    else el.setAttribute(k, v === true ? "" : v);
  }
  for (const k of kids.flat(Infinity)) if (k != null && k !== false) el.append(k.nodeType ? k : document.createTextNode(k));
  return el;
};

// append/replaceChildren would write "null" for the parts left out.
const parts = (kids) => kids.flat(Infinity).filter((k) => k != null && k !== false);
const add = (el, ...kids) => el.append(...parts(kids));
const fill = (el, ...kids) => el.replaceChildren(...parts(kids));

async function call(method, path, body) {
  const r = await fetch(path, { method, cache: "no-store", headers: { "content-type": "application/json" }, body: body ? JSON.stringify(body) : undefined });
  const j = await r.json().catch(() => ({}));
  if (!r.ok || j.error) throw new Error(j.error || `Trill answered ${r.status}`);
  return j;
}

const CSS = `
.setup { width: min(760px, calc(100vw - 24px)); max-height: min(92vh, 900px); }
.setup .dlg-body { padding: 12px 24px 20px; }
.setup-steps { display: flex; gap: 6px; flex-wrap: wrap; margin: 8px 0 0; padding: 0; list-style: none; font-size: 15.5px; }
.setup-steps li { padding: 2px 10px; border-radius: var(--r-m); border: 1px solid var(--line); color: var(--ink-2); }
.setup-steps li.on { background: var(--chosen); color: var(--chosen-ink); border-color: var(--chosen); }
.setup-steps li.done { border-color: var(--success); color: var(--success); }
.setup label.row { display: flex; gap: 10px; align-items: flex-start; margin: 8px 0; }
.setup .field { display: grid; gap: 4px; margin: 12px 0; }
.setup .field .inp { max-width: none; width: 100%; box-sizing: border-box; }
.setup .choice { display: flex; gap: 10px; align-items: flex-start; padding: 12px; border: 1px solid var(--line); border-radius: var(--r-s); margin: 8px 0; cursor: pointer; }
.setup .choice:has(input:checked) { border-color: var(--signal); box-shadow: inset 0 0 0 1px var(--signal); }
.setup .before { border-left: 4px solid var(--signal); padding: 4px 14px; margin: 12px 0; }
.setup .before li { margin: 6px 0; }
.setup .err { color: var(--danger); }
.setup .ok { color: var(--success); }
.setup .warn { color: var(--warning); }
.setup table { width: 100%; border-collapse: collapse; }
.setup td, .setup th { text-align: left; padding: 6px 8px 6px 0; border-bottom: 1px solid var(--line-2); vertical-align: top; }
.setup .folder-row { display: grid; grid-template-columns: 1fr auto auto auto; gap: 8px; align-items: center; margin: 8px 0; }
.setup .folder-row small { grid-column: 1 / -1; }
.setup-browse .browse-list { max-height: 260px; overflow-y: auto; border: 1px solid var(--line); border-radius: var(--r-s); margin: 8px 0; }
.setup-browse .browse-list button { display: block; width: 100%; text-align: left; padding: 6px 10px; background: none; border: 0; border-bottom: 1px solid var(--line-2); color: inherit; font: inherit; cursor: pointer; }
.setup-browse .browse-list button:hover { background: var(--line-2); }
.setup code { overflow-wrap: anywhere; }
@media (max-width: 600px) { .setup .folder-row { grid-template-columns: 1fr auto; } }
`;

export async function runSetup(info) {
  document.head.append(h("style", {}, CSS));
  // The address this page was opened at is the one people know Trill by.
  if (!/^(localhost|127\.|\[::1\]|\[::ffff:127\.)/.test(location.hostname)) info.address = location.hostname;
  const fixed = new Set(info.fixed || []);
  const W = {
    info,
    medic: {},
    name: info.name || "Trill",
    lyrion: false,
    found: null,
    take: { uuid: true, favorites: true, playlists: true, queues: true, stats: true, players: [] },
    folders: [
      ...(info.music_dirs || []).map((path) => ({ path, kind: "music" })),
      ...(info.audiobook_dirs || []).map((path) => ({ path, kind: "audiobooks" })),
    ],
  };
  const body = h("div", { class: "dlg-body" });
  const steps = h("ol", { class: "setup-steps" });
  const foot = h("div", { class: "dlg-foot" });
  const dlg = h("dialog", { class: "dlg setup", "aria-label": "Set up Trill" },
    h("div", { class: "dlg-head" }, h("h2", {}, "Set up Trill"), steps), body, foot);
  dlg.addEventListener("cancel", (e) => e.preventDefault());
  document.body.append(dlg);
  dlg.showModal();

  const order = () => ["welcome", ...(info.people ? [] : ["you"]), ...(W.lyrion ? ["lyrion"] : []), "library", "medic", "finish"];
  const titles = { welcome: "Welcome", you: "You", lyrion: "Lyrion", library: "Library", medic: "Medic", finish: "Finish" };
  let at = "welcome";
  const go = (step) => { at = step; render(); };
  const next = () => go(order()[order().indexOf(at) + 1]);
  const back = () => go(order()[Math.max(0, order().indexOf(at) - 1)]);
  const btn = (label, onclick, cls = "btn") => h("button", { type: "button", class: cls, onclick }, label);
  const busy = (fn, message) => async (e) => {
    const b = e?.currentTarget;
    if (b) b.disabled = true;
    message.textContent = "";
    try { await fn(); } catch (err) { message.textContent = err.message; message.className = "err"; } finally { if (b) b.disabled = false; }
  };

  return new Promise((done) => {
    W.done = done;
    render();
  });

  function render() {
    const list = order();
    fill(steps, ...list.map((s, i) => h("li", { class: s === at ? "on" : i < list.indexOf(at) ? "done" : "" }, titles[s])));
    fill(foot, );
    fill(body, );
    ({ welcome, you, lyrion, library, medic, finish })[at]();
    body.scrollTop = 0;
    body.querySelector("input:not([type=radio]):not([type=checkbox]), button")?.focus();
  }

  function beforeYouStart() {
    const addr = info.address ? h("code", {}, `${info.address}`) : "this computer's address";
    return h("div", { class: "before" },
      h("p", {}, h("b", {}, "Moving from Lyrion: a few things happen outside Trill."), " Have these in hand before you start:"),
      h("ol", {},
        h("li", {}, h("b", {}, "Lyrion's folder or address. "), "Trill reads Lyrion's prefs folder if it's on this computer (a Docker install keeps it in the folder mounted at ", h("code", {}, "/config"), "), or asks a running Lyrion over the network."),
        h("li", {}, h("b", {}, "Lyrion's identity. "), "Trill can take over Lyrion's server ID, so Squeezebox Radios, Touches, Booms and Controllers treat Trill as the server they already know. It takes effect when Trill restarts at the end."),
        h("li", {}, h("b", {}, "Lyrion's address. "), "Squeezebox hardware finds a server on its own, but squeezelite (", h("code", {}, "-s"), "), piCorePlayer and control apps such as Material or iPeng may have Lyrion's address saved. Either give them Trill's address, ", addr, `, port ${info.ports?.http ?? 9000}, or give this computer Lyrion's old address.`),
        h("li", {}, h("b", {}, "Stopping Lyrion. "), "When you finish, stop Lyrion and turn off its automatic start (", h("code", {}, "docker stop"), " and drop its restart policy, or ", h("code", {}, "systemctl disable --now lyrionmusicserver"), "). Two servers answering at once confuse players. If Lyrion ran on this computer, Trill needs ports ", `${info.ports?.http ?? 9000}, ${info.ports?.slimproto ?? 3483} and ${info.ports?.cli ?? 9090}`, " to itself.")));
  }

  function welcome() {
    const name = h("input", { class: "inp", value: W.name, maxlength: 64, disabled: fixed.has("name"), oninput: () => { W.name = name.value; } });
    const choice = (value, title, text) => h("label", { class: "choice" },
      h("input", { type: "radio", name: "start", checked: W.lyrion === value, onchange: () => { W.lyrion = value; render(); } }),
      h("span", {}, h("b", {}, title), h("br"), h("span", { class: "muted" }, text)));
    add(body, 
      h("p", {}, "A few questions and Trill is ready. Nothing here is final: everything can be changed later in Settings."),
      h("label", { class: "field" }, h("span", {}, "What should players and apps call this server?"), name,
        fixed.has("name") ? h("small", { class: "muted" }, "Set when Trill starts (--name)") : null),
      h("p", {}, h("b", {}, "Is Trill replacing a Lyrion Music Server (or Logitech Media Server)?")),
      choice(false, "Start fresh", "Choose your music folders and go."),
      choice(true, "Move from Lyrion", "Bring over its folders, players, favourites, playlists, play counts and ratings."),
      W.lyrion ? beforeYouStart() : null);
    add(foot, info.people ? btn("Skip setup", skip, "btn quiet") : null, btn("Next", next));
  }

  async function skip() {
    if (!await ask("Skip setup? You can choose folders later in Settings.")) return;
    await call("POST", "/api/setup/skip").catch(() => {});
    dlg.close();
    W.done();
  }

  function you() {
    const msg = h("p", { role: "status" });
    const name = h("input", { class: "inp", autocomplete: "name", maxlength: 60 });
    const pin = h("input", { class: "inp", type: "password", inputmode: "numeric", autocomplete: "new-password" });
    const again = h("input", { class: "inp", type: "password", inputmode: "numeric", autocomplete: "new-password" });
    add(body, 
      h("p", {}, "You'll be the first admin: the person who can change settings and add the rest of the household. Admins need a PIN, so children can't sign in as them."),
      h("label", { class: "field" }, h("span", {}, "Your name"), name),
      h("label", { class: "field" }, h("span", {}, "PIN"), pin),
      h("label", { class: "field" }, h("span", {}, "PIN again"), again));
    add(foot, msg);
    const save = busy(async () => {
      if (!name.value.trim()) throw new Error("Enter your name");
      if (!pin.value) throw new Error("Choose a PIN");
      if (pin.value !== again.value) throw new Error("The PINs don't match");
      await call("POST", "/api/setup/begin");
      const made = await call("POST", "/api/people", { name: name.value.trim(), role: "admin", pin: pin.value });
      await call("POST", "/api/login", { user_id: made.id, pin: pin.value });
      info.people = 1;
      W.me = made.id;
      at = order()[order().indexOf("welcome") + 1];
      render();
    }, msg);
    again.addEventListener("keydown", (e) => { if (e.key === "Enter") save(e); });
    add(foot, btn("Back", back, "btn quiet"), btn("Next", save));
  }

  function lyrion() {
    const msg = h("p", { role: "status" });
    const installs = info.lyrion_installs || [];
    let kind = W.source?.kind || "files";
    const path = h("input", { class: "inp", value: W.source?.path || installs[0] || "", placeholder: "/var/lib/squeezeboxserver/prefs" });
    const address = h("input", { class: "inp", value: W.source?.address || "", placeholder: "192.168.1.5 or lyrion.local:9000" });
    const pick = (value, title, text, input) => h("label", { class: "choice" },
      h("input", { type: "radio", name: "lyrion-source", checked: kind === value, onchange: () => { kind = value; } }),
      h("span", { style: "flex: 1" }, h("b", {}, title), h("br"), h("span", { class: "muted" }, text), h("div", { class: "field" }, input)));
    const result = h("div");
    add(body, 
      pick("files", "Read Lyrion's files", installs.length ? `Found here: ${installs.join(", ")}` : "Its prefs folder, holding server.prefs. Brings the most, including last-played dates.", path),
      pick("server", "Ask a running Lyrion", "For a Lyrion on another computer. It can't share last-played dates or presets.", address),
      h("div", {}, btn("Read Lyrion", busy(async () => {
        W.source = kind === "files" ? { kind, path: path.value } : { kind, address: address.value };
        const r = await call("POST", "/api/setup/lyrion", W.source);
        W.found = r.found;
        W.take.players = r.found.players.filter((p) => !p.bridge).map((p) => p.id);
        // Lyrion's folders replace whatever was there, keeping fixed ones.
        W.folders = r.found.folders.map((f) => ({ path: f.path, kind: f.kind, lyrion: f.lyrion }));
        showFound(result);
      }, msg))), msg, result);
    if (W.found) showFound(result);
    add(foot, btn("Back", back, "btn quiet"), btn("Next", async () => {
      if (!W.found && !await ask("Carry on without reading Lyrion?")) return;
      next();
    }));
  }

  function showFound(box) {
    const f = W.found;
    const tick = (key, label, detail) => h("label", { class: "row" },
      h("input", { type: "checkbox", checked: W.take[key], onchange: (e) => { W.take[key] = e.target.checked; } }),
      h("span", {}, label, detail ? h("small", { class: "muted" }, ` ${detail}`) : null));
    const presets = f.players.reduce((n, p) => n + p.presets.length, 0);
    const queued = f.players.filter((p) => p.queue_len).length;
    const groups = new Set(f.players.map((p) => p.sync_group).filter(Boolean)).size;
    const players = h("table", {}, h("tbody", {}, f.players.map((p) => h("tr", {},
      h("td", {}, h("input", { type: "checkbox", "aria-label": `Bring over ${p.name}`, checked: W.take.players.includes(p.id), onchange: (e) => {
        W.take.players = e.target.checked ? [...W.take.players, p.id] : W.take.players.filter((x) => x !== p.id);
      } })),
      h("td", {}, h("b", {}, p.name), h("br"), h("small", { class: "muted" }, p.id, p.bridge ? " · made by a Lyrion bridge plugin; Trill finds these devices itself" : "")),
      h("td", {}, h("small", { class: "muted" }, [p.queue_len ? `${p.queue_len} in its queue` : null, p.sync_group ? "in a sync group" : null, p.volume != null ? `volume ${p.volume}` : null].filter(Boolean).join(", ")))))));
    fill(box, 
      h("h3", {}, `Found ${f.source}`),
      f.notes.length ? h("ul", {}, f.notes.map((n) => h("li", { class: "muted" }, n))) : null,
      f.uuid ? tick("uuid", "Take over Lyrion's identity", `(server ID ${f.uuid}). Squeezebox hardware and apps carry on as if nothing changed. Stop Lyrion once you finish.`) : null,
      tick("favorites", `${f.favorites.length} favourites`, presets ? `and ${presets} player presets` : ""),
      tick("playlists", `${f.playlists.length} saved playlists`, "(they'll be yours)"),
      tick("queues", `What was in each player's queue`, `(${queued} players)`),
      tick("stats", `Play counts and ratings`, `(${f.played.toLocaleString()} played, ${f.rated.toLocaleString()} rated; only where Trill has none)`),
      h("h3", {}, `${f.players.length} players`, groups ? h("small", { class: "muted" }, ` in ${groups} sync group${groups === 1 ? "" : "s"}`) : null),
      h("p", { class: "muted" }, "Their names, volumes and sync groups come too. Players connected to Trill right now just take their Lyrion name."),
      players,
      h("p", {}, `Lyrion's ${f.folders.length} library folders are filled in on the next page.`));
  }

  function library() {
    const msg = h("p", { role: "status" });
    const locked = fixed.has("library.music_dirs") || fixed.has("library.audiobook_dirs");
    const rows = h("div");
    const draw = () => fill(rows, ...W.folders.map((f, i) => folderRow(f, i, draw, locked)));
    draw();
    add(body, 
      h("p", {}, "Where is your music? Add each folder, and say which hold audiobooks: those are kept apart, with bookmarks and bedtime stories."),
      locked ? h("p", { class: "warn" }, "Folders were given when Trill started (--music or --audiobooks), so they're shown but not changed here.") : null,
      rows,
      locked ? null : h("div", {}, btn("Add a folder", () => { W.folders.push({ path: "", kind: "music" }); draw(); rows.lastElementChild?.querySelector("input")?.focus(); }, "btn quiet")));
    add(foot, msg);
    add(foot, btn("Back", back, "btn quiet"), btn("Next", busy(async () => {
      W.folders = W.folders.filter((f) => f.path.trim());
      if (!W.folders.length && !await ask("Carry on without any folders? Trill will have nothing to play from your own library.")) return;
      const missing = W.folders.filter((f) => f.status === "missing");
      if (missing.length) throw new Error(`${missing[0].path} isn't a folder on this computer`);
      next();
    }, msg)));
  }

  function folderRow(f, i, redraw, locked) {
    const status = h("small", { class: "muted" });
    const check = async () => {
      if (!f.path.trim()) { status.textContent = ""; return; }
      try {
        const r = await call("GET", `/api/setup/browse?path=${encodeURIComponent(f.path.trim())}`);
        f.status = "ok";
        status.className = r.audio ? "ok" : "warn";
        status.textContent = r.audio ? `Holds audio (${r.audio >= 1000 ? "lots of files" : `${r.audio} files at a quick look`})` : "No audio found at a quick look";
      } catch (e) {
        f.status = "missing";
        status.className = "err";
        status.textContent = f.lyrion && f.lyrion !== f.path ? `Not found. Lyrion called it ${f.lyrion}: where is it on this computer?` : e.message;
      }
    };
    const input = h("input", { class: "inp", value: f.path, placeholder: "/path/to/music", disabled: locked, "aria-label": "Folder", onchange: () => { f.path = input.value.trim(); check(); } });
    const kind = h("select", { class: "inp", disabled: locked, "aria-label": "Holds", onchange: () => { f.kind = kind.value; } },
      h("option", { value: "music" }, "Music"), h("option", { value: "audiobooks" }, "Audiobooks"));
    kind.value = f.kind;
    check();
    return h("div", { class: "folder-row" }, input, kind,
      locked ? null : btn("Browse", () => browse(f.path || "/", (p) => { f.path = p; input.value = p; check(); }), "btn quiet"),
      locked ? null : btn("Remove", () => { W.folders.splice(i, 1); redraw(); }, "btn quiet"),
      f.lyrion && f.lyrion !== f.path ? h("small", { class: "muted" }, `Lyrion: ${f.lyrion}`) : null, status);
  }

  function browse(start, chosen) {
    const list = h("div", { class: "browse-list" });
    const here = h("p", {}, h("code"));
    const msg = h("p", { role: "status" });
    let current = start;
    const pickDlg = h("dialog", { class: "dlg setup-browse", "aria-label": "Choose a folder" },
      h("div", { class: "dlg-head" }, h("h2", {}, "Choose a folder")),
      h("div", { class: "dlg-body" }, here, msg, list),
      h("div", { class: "dlg-foot" }, btn("Cancel", () => pickDlg.close(), "btn quiet"), btn("Use this folder", () => { chosen(current); pickDlg.close(); })));
    const open = async (path) => {
      try {
        const r = await call("GET", `/api/setup/browse?path=${encodeURIComponent(path)}`);
        current = r.path;
        fill(here, h("code", {}, r.path), " ", h("small", { class: "muted" }, r.audio ? `${r.audio >= 1000 ? "lots of" : r.audio} audio files` : "no audio at a quick look"));
        msg.textContent = "";
        fill(list, 
          r.parent ? h("button", { type: "button", onclick: () => open(r.parent) }, "⬑ Up a level") : null,
          ...r.folders.map((name) => h("button", { type: "button", onclick: () => open(`${r.path.replace(/\/$/, "")}/${name}`) }, `📁 ${name}`)));
      } catch (e) {
        msg.className = "err";
        msg.textContent = e.message;
        if (path !== "/") open("/");
      }
    };
    pickDlg.addEventListener("close", () => pickDlg.remove());
    document.body.append(pickDlg);
    pickDlg.showModal();
    open(start);
  }

  function medic() {
    const p = W.medic;
    const choice = (key, label, help) => h("label", { class: "choice" },
      h("input", { type: "checkbox", checked: !!p[key], onchange: e => { p[key] = e.target.checked; } }),
      h("span", {}, h("b", {}, label), h("small", {}, help)));
    add(body, h("h3", {}, "Let Medic help with music"),
      h("p", {}, "These options are voluntary. You can change them later in Medic. Nothing here rewrites your existing library."),
      choice("mtg", "Download models and analyse music locally", ["I accept the non-commercial ", h("a", { href: "https://creativecommons.org/licenses/by-nc-sa/4.0/", target: "_blank", rel: "noopener" }, "CC BY-NC-SA 4.0 terms"), " of the Music Technology Group models."]),
      choice("mb_genres", "Look up MusicBrainz genre votes", ["Send identifiers or artist and album searches. I accept the non-commercial ", h("a", { href: "https://musicbrainz.org/doc/About/Data_License", target: "_blank", rel: "noopener" }, "supplementary data terms"), "."]),
      choice("incoming", "Enrich newly imported music", "Automatically write enabled changes when filing an album or finding new music after the first library scan."));
    add(foot, btn("Back", back, "btn quiet"), btn("Next", next));
  }

  function finish() {
    const msg = h("p", { role: "status" });
    const f = W.found;
    const items = [
      ["Server name", W.name],
      ["Music", W.folders.filter((x) => x.kind === "music").map((x) => x.path).join(", ") || "none yet"],
      ["Audiobooks", W.folders.filter((x) => x.kind === "audiobooks").map((x) => x.path).join(", ") || "none"],
    ];
    if (f) {
      items.push(["From Lyrion", [
        W.take.uuid && f.uuid ? "its identity" : null,
        W.take.players.length ? `${W.take.players.length} players` : null,
        W.take.favorites ? "favourites" : null, W.take.playlists ? "playlists" : null,
        W.take.queues ? "queues" : null, W.take.stats ? "play counts and ratings" : null].filter(Boolean).join(", ") || "nothing"]);
    }
    add(body, 
      h("table", {}, h("tbody", {}, items.map(([k, v]) => h("tr", {}, h("th", { scope: "row" }, k), h("td", {}, v))))),
      h("p", {}, "Finishing saves these settings to ", h("code", {}, info.config_file || "the config file"), ", brings things over, then restarts Trill so it starts reading your folders. That takes a few seconds; this page carries on by itself."));
    add(foot, msg);
    add(foot, btn("Back", back, "btn quiet"), btn("Finish", busy(async () => {
      const lyrion = f ? { uuid: W.take.uuid, players: W.take.players, favorites: W.take.favorites, playlists: W.take.playlists, queues: W.take.queues, stats: W.take.stats } : null;
      const r = await call("POST", "/api/setup/finish", { medic: { ...W.medic, analysis: !!W.medic.mtg, musicbrainz: !!W.medic.mb_genres, genres: !!W.medic.mb_genres }, name: fixed.has("name") ? null : W.name, folders: W.folders.map(({ path, kind, lyrion: l }) => ({ path, kind, lyrion: l })), lyrion });
      done(r);
    }, msg)));
  }

  function done(r) {
    const rep = r.report;
    const lyrionAddr = W.found?.address;
    fill(body, 
      h("h3", {}, "Trill is set up"),
      rep ? h("ul", {},
        h("li", {}, `${rep.players + rep.players_connected} players`),
        h("li", {}, `${rep.favorites} favourites`),
        h("li", {}, `${rep.playlists} playlists`),
        h("li", {}, `${rep.stats.toLocaleString()} tracks' play counts and ratings`),
        rep.skipped.length ? h("li", { class: "muted" }, `Left out (Trill doesn't play these): ${rep.skipped.join(", ")}`) : null) : null,
      W.found ? h("div", { class: "before" },
        h("p", {}, h("b", {}, "Still to do, outside Trill:")),
        h("ol", {},
          h("li", {}, "Stop Lyrion and turn off its automatic start."),
          h("li", {}, "Players or apps that had Lyrion's address saved", lyrionAddr ? ` (${lyrionAddr})` : "", " need Trill's: ", h("code", {}, `${info.address || "this computer"}:${info.ports?.http ?? 9000}`), "."),
          W.take.uuid && W.found.uuid ? h("li", {}, "Squeezebox Radios and Touches may need turning off and on again to find Trill under Lyrion's identity.") : null)) : null,
      h("p", { class: "muted", role: "status" }, r.restart
        ? (r.bedtime?.length ? `Trill restarts once the bedtime story on ${r.bedtime.join(", ")} has finished.` : "Restarting Trill…")
        : "Done."));
    fill(foot, btn("Start listening", () => location.reload()));
    if (r.restart) waitForRestart();
  }

  async function waitForRestart() {
    // Gone, then back: reload into the newly started Trill.
    let gone = false;
    for (let i = 0; i < 600; i++) {
      await new Promise((ok) => setTimeout(ok, 1000));
      const up = await fetch("/api/setup", { cache: "no-store" }).then((x) => x.ok).catch(() => false);
      if (!up) gone = true;
      else if (gone) return location.reload();
    }
  }
}
