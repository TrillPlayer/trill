// Sets up a Songboard from Settings over USB (Web Serial). Trill gives the
// board its firmware, its own address, the linked player and a new key, and
// the browser writes them with your Wi-Fi details through MicroPython's raw
// REPL. The Wi-Fi password goes from this page to the board only.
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
const UF2 = "https://github.com/pimoroni/interstate75/releases/download/v0.0.5/i75w_rp2040-v0.0.5-micropython.uf2";
// JSON strings are valid Python string literals.
const py = (value) => JSON.stringify(String(value));

/** MicroPython's raw REPL over a serial port. */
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
    throw new Error("This doesn't look like a board running MicroPython.");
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

  async writeFile(name, text, progress) {
    const bytes = new TextEncoder().encode(text);
    await this.exec(`import ubinascii\nf=open(${py(name)},'wb')\nw=lambda s:f.write(ubinascii.a2b_base64(s))`);
    for (let i = 0; i < bytes.length; i += 1152) {
      let raw = "";
      for (const b of bytes.slice(i, i + 1152)) raw += String.fromCharCode(b);
      await this.exec(`w('${btoa(raw)}')`);
      progress?.(Math.min(i + 1152, bytes.length) / bytes.length);
    }
    await this.exec("f.close()");
    const size = await this.exec(`import os\nprint(os.stat(${py(name)})[6])`);
    if (Number(size) !== bytes.length) throw new Error(`Writing ${name} failed.`);
  }

  async close() {
    try { await this.write("\x02"); } catch {}
    try { this.reader.cancel(); } catch {}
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

const PROBE = `import sys,machine,ubinascii,os
try:
 import interstate75;i=1
except ImportError:i=0
print(ubinascii.hexlify(machine.unique_id()).decode(),i,'.'.join(str(x) for x in sys.implementation.version[:3]),int('main.py' in os.listdir()))`;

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

const CLEAN = `import os
for f in os.listdir():
 if f in ('songboard.json','ota_state.json','crash.log','app.mpy','ota.mpy','boot.mpy') or f.endswith(('.new','.del','.bak')) or f.startswith('.upload-'):os.remove(f)`;

/**
 * Opens the installer. players: [{playerid, name}]; api(method, path, body)
 * is app.js's; done() runs when the dialog closes after an install.
 */
export function openSongboardInstaller({ players, api, done }) {
  const body = h("div", { class: "dlg-body" });
  const foot = h("div", { class: "dlg-foot" });
  const dlg = h("dialog", { class: "dlg songboard-install", "aria-label": "Set up a Songboard" },
    h("div", { class: "dlg-head" }, h("h2", {}, "Set up a Songboard")), body, foot);
  let repl = null;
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
  const message = h("p", { role: "status" });
  const fail = (error) => { message.className = "err"; message.textContent = error.message || String(error); };

  start();

  function start() {
    message.textContent = "";
    fill(body,
      h("p", {}, "Plug the Songboard into this computer with a USB data cable, then choose Connect and pick the board."),
      h("details", {}, h("summary", {}, "Is this a brand-new board?"),
        h("p", {}, "A new Interstate 75 W needs MicroPython first. Download ",
          h("a", { href: UF2, rel: "noopener" }, "Pimoroni’s MicroPython for the RP2040"),
          ". Hold the BOOT button while you tap RST, and a drive called RPI-RP2 appears. Drag the downloaded file onto it. The board restarts by itself, and then you can connect.")),
      message);
    const connect = btn("Connect", async (e) => {
      e.currentTarget.disabled = true;
      message.className = "";
      message.textContent = "Connecting…";
      try {
        const port = await navigator.serial.requestPort({ filters: [{ usbVendorId: 0x2e8a }] });
        repl = new Repl(port);
        await repl.open();
        await repl.enter();
        const [id, interstate, version, hasApp] = (await repl.exec(PROBE)).split(/\s+/);
        if (interstate !== "1") throw new Error("This board isn’t running Pimoroni’s Interstate 75 MicroPython. Install it first (see “Is this a brand-new board?”).");
        const setup = await api("GET", "/api/songboards/install");
        if (setup.error) throw new Error(setup.error);
        details({ id, version, hasApp: hasApp === "1", setup });
      } catch (error) {
        await repl?.close();
        repl = null;
        if (error.name === "NotFoundError") message.textContent = "";
        else fail(error);
        e.target.disabled = false;
      }
    });
    fill(foot, btn("Cancel", close, "btn quiet"), connect);
  }

  function details(board) {
    message.textContent = "";
    const name = h("input", { required: true, maxlength: 80, value: "Songboard", autocomplete: "off" });
    const player = h("select", { required: true },
      h("option", { value: "" }, "Choose a player"),
      players.map((p) => h("option", { value: p.playerid }, p.name || p.playerid)));
    const ssid = h("input", { required: true, maxlength: 32, autocomplete: "off", autocapitalize: "off", spellcheck: "false" });
    const password = h("input", { type: "password", maxlength: 64, autocomplete: "off" });
    const host = h("input", { required: true, value: board.setup.host || "", inputmode: "decimal", autocomplete: "off", placeholder: "192.168.1.10" });
    const port = h("input", { required: true, type: "number", min: 1, max: 65535, value: board.setup.port || 9000 });
    const form = h("form", { onsubmit: (e) => { e.preventDefault(); install(board, {
      name: name.value.trim(), player: player.value, ssid: ssid.value, password: password.value,
      host: host.value.trim(), port: Number(port.value),
    }); } },
      h("p", { class: "muted" }, `Found a board running MicroPython ${board.version}.`,
        board.hasApp ? " Its current Songboard settings will be replaced." : null),
      h("label", { class: "field" }, h("span", {}, "Name"), name),
      h("label", { class: "field" }, h("span", {}, "Linked player"), player),
      h("label", { class: "field" }, h("span", {}, "Wi-Fi network"), ssid),
      h("label", { class: "field" }, h("span", {}, "Wi-Fi password", h("small", {}, "Sent to the board over USB only. Trill doesn’t keep it.")), password),
      h("details", { open: !board.setup.host }, h("summary", {}, "Trill’s address for the board"),
        h("p", { class: "muted" }, "The board connects to Trill on your network over plain HTTP, so use this computer’s local IP address, not a web address."),
        h("label", { class: "field" }, h("span", {}, "IP address"), host),
        h("label", { class: "field" }, h("span", {}, "Port"), port)),
      message);
    fill(body, form);
    const go = h("button", { class: "btn", type: "submit" }, "Install");
    go.setAttribute("form", form.id = "songboard-install-form");
    fill(foot, btn("Cancel", close, "btn quiet"), go);
    (players.length ? name : ssid).focus();
  }

  async function install(board, input) {
    const steps = [];
    const list = h("ol", { class: "songboard-steps" });
    const step = (text) => {
      steps.at(-1)?.classList.replace("on", "done");
      const li = h("li", { class: "on" }, text);
      steps.push(li);
      list.append(li);
      return li;
    };
    message.className = "";
    message.textContent = "";
    fill(body, h("p", {}, "Keep the board plugged in until this finishes."), list, message);
    fill(foot, btn("Cancel", close, "btn quiet"));
    try {
      step("Checking the board can join Wi-Fi and reach Trill…");
      const [connected, status, ip, reach] = (await repl.exec(wifiTest(input.ssid, input.password, input.host, input.port), 30000)).split(/\s+/);
      if (connected !== "1") {
        throw new Error(status === "-3" ? "The Wi-Fi password was rejected."
          : status === "-2" ? `The board can’t see a network called “${input.ssid}”. It needs a 2.4 GHz network.`
          : "The board couldn’t join the Wi-Fi network.");
      }
      if (reach !== "ok") throw new Error(`The board joined Wi-Fi as ${ip} but can’t reach Trill at ${input.host}:${input.port}. Check Trill’s address.`);

      step("Registering the board with Trill…");
      const registered = await api("POST", "/api/songboards/install", { id: board.id, name: input.name, player: input.player });
      if (registered.error) throw new Error(registered.error);

      const files = [
        ["secrets.py", `WIFI_SSID = ${py(input.ssid)}\nWIFI_PASSWORD = ${py(input.password)}\nOTA_KEY = ${py(registered.key)}\n`],
        ["device_config.py", `API_HOST = ${py(input.host)}\nAPI_PORT = ${input.port}\nDEFAULT_PLAYER = ${py(input.player)}\n`],
        ...["boot.py", "ota.py", "app.py", "main.py"].map((name) => [name, board.setup.files[name]]),
      ];
      const writing = step("Writing Songboard…");
      // main.py goes last, so a half-written board doesn't start the app.
      await repl.exec("import os\nif 'main.py' in os.listdir():os.remove('main.py')");
      await repl.exec(CLEAN);
      let done = 0;
      const total = files.reduce((sum, [, text]) => sum + text.length, 0);
      for (const [name, text] of files) {
        await repl.writeFile(name, text, (part) => {
          writing.textContent = `Writing Songboard… ${Math.round(((done + part * text.length) / total) * 100)}%`;
        });
        done += text.length;
      }
      installed = true;

      step("Restarting the board and waiting for it to check in…");
      await repl.write("import machine\nmachine.reset()\x04").catch(() => {});
      await sleep(500);
      await repl.close();
      repl = null;
      const deadline = Date.now() + 90000;
      let online = null;
      while (!online && Date.now() < deadline && dlg.open) {
        await sleep(3000);
        const list = await api("GET", "/api/songboards").catch(() => null);
        online = list?.boards?.find((b) => b.id === board.id && b.online);
      }
      steps.at(-1).classList.replace("on", "done");
      message.textContent = online
        ? `${input.name} is online at ${online.address}. It shows lyrics when ${players.find((p) => p.playerid === input.player)?.name || "its player"} plays.`
        : `${input.name} is installed but hasn’t checked in yet. Connect its panel power supply and it appears in Devices once it starts.`;
      fill(foot, btn("Done", close));
    } catch (error) {
      steps.at(-1)?.classList.replace("on", "failed");
      fail(error);
      if (repl && !installed) fill(foot, btn("Cancel", close, "btn quiet"), btn("Back", () => details(board)));
      else fill(foot, btn("Close", close));
    }
  }
}
