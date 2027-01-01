// Sets up a Songboard from Settings over USB. Songboard's image (Pimoroni's
// MicroPython with Songboard on its filesystem) goes onto the board's
// RPI-RP2 drive through the File System Access API, like a drag and drop.
// Then, over Web Serial and MicroPython's raw REPL, the browser writes the
// board's own settings: Wi-Fi, Trill's address, the linked player and a key
// Trill makes for it. Neither needs drivers or udev rules: the drive is a
// USB stick and the board's serial port is an ordinary one.
// The Wi-Fi password goes from this page to the board only.
// app.js loads this when an admin chooses "Set up a Songboard".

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
const fill = (el, ...kids) => el.replaceChildren(...kids.flat(Infinity).filter((k) => k != null && k !== false));
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
// JSON strings are valid Python string literals.
const py = (value) => JSON.stringify(String(value));
const RPI = 0x2e8a;
// ------------------------------------------------------------------ MicroPython's raw REPL

class Repl {
  constructor(port) {
    this.port = port;
    this.buf = new Uint8Array(0);
    this.wake = null;
    this.closed = false;
  }

  async open() {
    await this.port.open({ baudRate: 115200 });
    this.writer = this.port.writable.getWriter();
    this.reader = this.port.readable.getReader();
    (async () => {
      try {
        for (;;) {
          const { value, done } = await this.reader.read();
          if (done) break;
          const joined = new Uint8Array(this.buf.length + value.length);
          joined.set(this.buf);
          joined.set(value, this.buf.length);
          this.buf = joined;
          this.wake?.();
        }
      } catch {}
      this.closed = true;
      this.wake?.();
    })();
  }

  async write(text) {
    await this.writer.write(typeof text === "string" ? new TextEncoder().encode(text) : text);
  }

  /** Waits for marker, and returns what came before it. */
  async until(marker, ms) {
    const want = new TextEncoder().encode(marker);
    const deadline = Date.now() + ms;
    for (;;) {
      const at = find(this.buf, want);
      if (at >= 0) {
        const before = this.buf.slice(0, at);
        this.buf = this.buf.slice(at + want.length);
        return new TextDecoder().decode(before);
      }
      if (this.closed) throw new Error("The board disconnected.");
      const left = deadline - Date.now();
      if (left <= 0) throw new Error("The board stopped answering.");
      await new Promise((r) => { this.wake = r; setTimeout(r, Math.min(left, 200)); });
      this.wake = null;
    }
  }

  async enter() {
    for (let attempt = 0; attempt < 3; attempt++) {
      await this.write("\r\x03\x03");
      await sleep(300);
      this.buf = new Uint8Array(0);
      await this.write("\r\x01");
      try {
        await this.until("raw REPL; CTRL-B to exit\r\n>", 2000);
        return;
      } catch {}
    }
    throw new Error("The board isn’t answering over USB. Unplug it, plug it back in and try again.");
  }

  /** Runs code and returns what it printed; a Python error is thrown. */
  async exec(code, ms = 10000) {
    const bytes = new TextEncoder().encode(code);
    for (let i = 0; i < bytes.length; i += 256) {
      await this.write(bytes.slice(i, i + 256));
      await sleep(10);
    }
    await this.write("\x04");
    await this.until("OK", 3000);
    const out = await this.until("\x04", ms);
    const err = await this.until("\x04", 3000);
    await this.until(">", 3000);
    if (err.trim()) throw new Error(err.trim().split("\n").pop());
    return out.trim();
  }

  async writeFile(name, text) {
    const bytes = new TextEncoder().encode(text);
    let raw = "";
    for (const b of bytes) raw += String.fromCharCode(b);
    await this.exec(`import ubinascii\nwith open(${py(name)},'wb') as f:f.write(ubinascii.a2b_base64('${btoa(raw)}'))`);
    const size = await this.exec(`import os\nprint(os.stat(${py(name)})[6])`);
    if (Number(size) !== bytes.length) throw new Error(`Writing ${name} failed.`);
  }

  /** Sends the board to its USB bootloader. */
  async bootloader() {
    await this.write("import machine\nmachine.bootloader()\x04").catch(() => {});
    await sleep(300);
  }

  async reset() {
    await this.write("import machine\nmachine.reset()\x04").catch(() => {});
    await sleep(300);
  }

  async close() {
    try { await this.write("\x02"); } catch {}
    try { await this.reader.cancel(); } catch {}
    try { this.reader.releaseLock(); } catch {}
    try { this.writer.releaseLock(); } catch {}
    try { await this.port.close(); } catch {}
  }
}

function find(haystack, needle) {
  outer: for (let i = 0; i + needle.length <= haystack.length; i++) {
    for (let j = 0; j < needle.length; j++) if (haystack[i + j] !== needle[j]) continue outer;
    return i;
  }
  return -1;
}

const PROBE = `import machine,ubinascii,os
try:
 import interstate75;i=1
except ImportError:i=0
l=os.listdir()
print(ubinascii.hexlify(machine.unique_id()).decode(),i,int('main.py' in l and ('app.mpy' in l or 'app.py' in l)),int('secrets.py' in l))`;

const wifiTest = (ssid, password, host, port) => `import network,time,socket
w=network.WLAN(network.STA_IF)
w.active(True)
w.disconnect()
w.connect(${py(ssid)},${py(password)})
t=time.time()
while not w.isconnected() and time.time()-t<20:
 if w.status()<0:break
 time.sleep(0.25)
r='no'
if w.isconnected():
 s=socket.socket()
 s.settimeout(5)
 try:
  s.connect(socket.getaddrinfo(${py(host)},${Number(port)})[0][-1]);r='ok'
 except Exception:pass
 s.close()
print(int(w.isconnected()),w.status(),w.ifconfig()[0],r)`;

const FORGET = `import os
for f in ('songboard.json','ota_state.json','crash.log'):
 if f in os.listdir():os.remove(f)`;

// ------------------------------------------------------------------ the dialog

/**
 * Opens the installer. players: [{playerid, name}]; api(method, path, body)
 * and webFetch(path, options) are app.js's; done() runs when the dialog
 * closes after an install.
 */
export function openSongboardInstaller({ players, api, webFetch, done }) {
  const body = h("div", { class: "dlg-body" });
  const foot = h("div", { class: "dlg-foot" });
  const message = h("p", { role: "status" });
  const dlg = h("dialog", { class: "dlg songboard-install", "aria-label": "Set up a Songboard" },
    h("div", { class: "dlg-head" }, h("h2", {}, "Set up a Songboard")), body, h("div", { class: "dlg-status" }, message), foot);
  let repl = null;
  let image = null;
  let installed = false;
  const close = async () => {
    await repl?.close();
    repl = null;
    dlg.close();
    dlg.remove();
    if (installed) done?.();
  };
  dlg.addEventListener("cancel", (e) => { e.preventDefault(); close(); });
  document.body.append(dlg);
  dlg.showModal();
  const btn = (label, onclick, cls = "btn") => h("button", { type: "button", class: cls, onclick }, label);
  const say = (text, error) => { message.className = error ? "err" : ""; message.textContent = text || ""; };
  // Runs one step from a button, showing its error and enabling the button again.
  const step = (fn) => async (e) => {
    const button = e?.currentTarget;
    if (button) button.disabled = true;
    say("");
    try { await fn(); } catch (error) {
      if (error.name !== "NotFoundError") say(error.message || String(error), true); // NotFoundError: the chooser was cancelled
      if (button?.isConnected) button.disabled = false;
    }
  };
  const progress = h("ol", { class: "songboard-steps" });
  const mark = (text) => {
    progress.querySelector("li.on")?.classList.replace("on", "done");
    const li = h("li", { class: "on" }, text);
    progress.append(li);
    return li;
  };
  const failed = () => progress.querySelector("li.on")?.classList.replace("on", "failed");

  start();

  const forget = async () => {
    await repl?.close();
    repl = null;
  };
  const pickPort = () => navigator.serial.requestPort({ filters: [{ usbVendorId: RPI }] });

  function start() {
    say("");
    fill(body,
      h("p", {}, "Plug the Songboard into this computer with a USB data cable, choose Connect, and pick the board."),
      h("p", { class: "muted" }, "A brand-new board isn’t listed, as it has nothing installed yet. Choose “New board” instead."));
    fill(foot, btn("Cancel", close, "btn quiet"), btn("New board", step(async () => { await forget(); installImage(false); }), "btn quiet"),
      btn("Connect", step(async () => {
        await forget();
        const board = await connect(await pickPort());
        if (board.songboard) await details(board);
        else installImage(true);
      })));
  }

  async function loadImage() {
    if (image) return image;
    const reply = await webFetch("/api/songboards/image");
    if (!reply.ok) throw new Error((await reply.json().catch(() => ({}))).error || "Couldn’t get the Songboard image from Trill.");
    image = await reply.arrayBuffer();
    return image;
  }

  // Puts the image on the board's RPI-RP2 drive. A running board is sent
  // there from the page; a new board shows the drive by itself.
  async function installImage(running) {
    say("Getting Songboard from Trill…");
    fill(body);
    fill(foot, btn("Cancel", close, "btn quiet"));
    await loadImage();
    if (running) {
      await repl.bootloader();
      await forget();
    }
    say("");
    const url = URL.createObjectURL(new Blob([image], { type: "application/octet-stream" }));
    fill(body,
      h("p", {}, running ? "The board has restarted as a USB drive called RPI-RP2. "
        : "A new board appears as a USB drive called RPI-RP2. If it doesn’t, hold its BOOT button while you tap RST. ",
        "Choose “Install” and pick that drive."),
      h("p", { class: "muted" }, "Or ", h("a", { href: url, download: "songboard.uf2" }, "download songboard.uf2"),
        " and drag it onto the drive yourself, then choose Continue."));
    const install = btn("Install", step(async () => {
      const drive = await window.showDirectoryPicker({ id: "rpi-rp2", mode: "readwrite" });
      const info = await drive.getFileHandle("INFO_UF2.TXT").then((f) => f.getFile()).then((f) => f.text()).catch(() => "");
      if (!/Board-ID: RPI-RP2\b/.test(info)) throw new Error("That isn’t the board’s RPI-RP2 drive. Pick the drive itself.");
      say("Installing… the board restarts by itself when it’s done.");
      const file = await drive.getFileHandle("songboard.uf2", { create: true });
      const out = await file.createWritable();
      try {
        await out.write(image);
        await out.close();
      } catch {
        // The board restarts as soon as it has every block, which can cut
        // off the browser finishing the file. That's success.
      }
      await waitForBoard();
    }));
    fill(foot, btn("Cancel", close, "btn quiet"), btn("Continue", step(waitForBoard), "btn quiet"), install);
  }

  // After installing, the board comes back as a serial port. The browser
  // may already have permission for it; if not, ask.
  async function waitForBoard() {
    say("Waiting for the board to restart…");
    fill(foot, btn("Cancel", close, "btn quiet"));
    for (let i = 0; i < 15; i++) {
      await sleep(1000);
      for (const port of await navigator.serial.getPorts()) {
        if (port.getInfo().usbVendorId !== RPI) continue;
        const board = await connect(port).catch(() => null);
        if (board?.songboard) return details(board);
        await forget();
      }
    }
    say("");
    fill(body, h("p", {}, "Songboard is installed. Choose Continue and pick the board, so Trill can give it its settings."));
    fill(foot, btn("Cancel", close, "btn quiet"), btn("Continue", step(async () => {
      await forget();
      const board = await connect(await pickPort());
      if (!board.songboard) {
        await forget();
        throw new Error("MicroPython is on the board but Songboard’s files aren’t. Choose Cancel and install again.");
      }
      await details(board);
    })));
  }

  // Opens the board's serial port and reads what's on it. The port is let go
  // again if anything fails, so the next try can open it.
  async function connect(port) {
    await openSerial(port);
    try {
      return await probe();
    } catch (error) {
      await forget();
      throw error;
    }
  }

  async function openSerial(port) {
    repl = new Repl(port);
    try {
      await repl.open();
      await repl.enter();
    } catch (error) {
      await repl.close();
      repl = null;
      throw error;
    }
  }

  async function probe() {
    const [id, interstate, songboard, configured] = (await repl.exec(PROBE)).split(/\s+/);
    if (interstate !== "1") throw new Error("This board isn’t running Pimoroni’s Interstate 75 MicroPython.");
    return { id, songboard: songboard === "1", configured: configured === "1" };
  }

  async function details(board) {
    const setup = await api("GET", "/api/songboards/install");
    if (setup.error) throw new Error(setup.error);
    say("");
    const name = h("input", { required: true, maxlength: 80, value: "Songboard", autocomplete: "off" });
    const player = h("select", { required: true },
      h("option", { value: "" }, "Choose a player"),
      players.map((p) => h("option", { value: p.playerid }, p.name || p.playerid)));
    const ssid = h("input", { required: true, maxlength: 32, autocomplete: "off", autocapitalize: "off", spellcheck: "false" });
    const password = h("input", { type: "password", maxlength: 64, autocomplete: "off" });
    const host = h("input", { required: true, value: setup.host || "", inputmode: "decimal", autocomplete: "off", placeholder: "192.168.1.10" });
    const port = h("input", { required: true, type: "number", min: 1, max: 65535, value: setup.port || 9000 });
    const form = h("form", { id: "songboard-install-form", onsubmit: (e) => { e.preventDefault(); configure(board, {
      name: name.value.trim(), player: player.value, ssid: ssid.value, password: password.value,
      host: host.value.trim(), port: Number(port.value),
    }); } },
      board.configured ? h("p", { class: "muted" }, "These replace the board’s current settings and key.") : null,
      h("label", { class: "field" }, h("span", {}, "Name"), name),
      h("label", { class: "field" }, h("span", {}, "Linked player"), player),
      h("label", { class: "field" }, h("span", {}, "Wi-Fi network", h("small", {}, "The board needs a 2.4 GHz network.")), ssid),
      h("label", { class: "field" }, h("span", {}, "Wi-Fi password", h("small", {}, "Sent to the board over USB only. Trill doesn’t keep it.")), password),
      h("details", { open: !setup.host }, h("summary", {}, "Trill’s address for the board"),
        h("p", { class: "muted" }, "The board connects to Trill on your network over plain HTTP, so use this computer’s local IP address, not a web address."),
        h("label", { class: "field" }, h("span", {}, "IP address"), host),
        h("label", { class: "field" }, h("span", {}, "Port"), port)));
    fill(body, form);
    fill(foot, btn("Cancel", close, "btn quiet"),
      btn("Reinstall Songboard", step(() => installImage(true)), "btn quiet"),
      h("button", { class: "btn", type: "submit", form: form.id }, "Finish"));
    name.focus();
    name.select();
  }

  async function configure(board, input) {
    say("");
    fill(body, h("p", {}, "Keep the board plugged in until this finishes."), progress);
    fill(foot, btn("Cancel", close, "btn quiet"));
    dlg.dataset.busy = "1"; // a stray press outside doesn't cut it off
    try {
      mark("Checking the board can join Wi-Fi and reach Trill…");
      const [connected, status, ip, reach] = (await repl.exec(wifiTest(input.ssid, input.password, input.host, input.port), 30000)).split(/\s+/);
      if (connected !== "1") {
        throw new Error(status === "-3" ? "The Wi-Fi password was rejected."
          : status === "-2" ? `The board can’t see a network called “${input.ssid}”. It needs a 2.4 GHz network.`
          : "The board couldn’t join the Wi-Fi network.");
      }
      if (reach !== "ok") throw new Error(`The board joined Wi-Fi as ${ip} but can’t reach Trill at ${input.host}:${input.port}. Check Trill’s address.`);

      mark("Linking the board to Trill…");
      const registered = await api("POST", "/api/songboards/install", { id: board.id, name: input.name, player: input.player });
      if (registered.error) throw new Error(registered.error);
      await repl.exec(FORGET);
      await repl.writeFile("device_config.py", `API_HOST = ${py(input.host)}\nAPI_PORT = ${input.port}\nDEFAULT_PLAYER = ${py(input.player)}\n`);
      await repl.writeFile("secrets.py", `WIFI_SSID = ${py(input.ssid)}\nWIFI_PASSWORD = ${py(input.password)}\nOTA_KEY = ${py(registered.key)}\n`);
      installed = true;

      mark("Restarting the board and waiting for it to check in…");
      await repl.reset();
      await repl.close();
      repl = null;
      const deadline = Date.now() + 90000;
      let online = null;
      while (!online && Date.now() < deadline && dlg.open) {
        await sleep(3000);
        const list = await api("GET", "/api/songboards").catch(() => null);
        online = list?.boards?.find((b) => b.id === board.id && b.online);
      }
      progress.querySelector("li.on")?.classList.replace("on", "done");
      const follows = players.find((p) => p.playerid === input.player)?.name || "its player";
      say(online
        ? `${input.name} is online at ${online.address}. It shows lyrics when ${follows} plays.`
        : `${input.name} is set up but hasn’t checked in yet. Connect its panel power supply. It appears in Devices once it starts.`);
      fill(foot, btn("Done", close));
    } catch (error) {
      failed();
      say(error.message || String(error), true);
      if (repl && !installed) fill(foot, btn("Cancel", close, "btn quiet"), btn("Back", () => details(board)));
      else fill(foot, btn("Close", close));
    } finally { delete dlg.dataset.busy; }
  }
}
