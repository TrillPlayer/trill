// Sets up a Songboard from Settings over USB. A blank board (or one sent to
// its bootloader) is flashed over WebUSB with the Songboard image: Pimoroni's
// MicroPython with Songboard already on its filesystem. Then, over Web Serial
// and MicroPython's raw REPL, the browser writes the board's own settings:
// Wi-Fi, Trill's address, the linked player and a key Trill makes for it.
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
const RP2_BOOT = 0x0003;
const UDEV = 'SUBSYSTEM=="usb", ATTRS{idVendor}=="2e8a", MODE="0660", TAG+="uaccess"';

// ------------------------------------------------------------------ UF2 and the RP2040 bootloader

/** The flash contents of a UF2 file, as 4 KB sectors keyed by address. */
function uf2Sectors(buffer) {
  const view = new DataView(buffer);
  const sectors = new Map();
  for (let at = 0; at + 512 <= buffer.byteLength; at += 512) {
    if (view.getUint32(at, true) !== 0x0a324655 || view.getUint32(at + 4, true) !== 0x9e5d5157) throw new Error("The Songboard image is damaged.");
    const flags = view.getUint32(at + 8, true);
    const addr = view.getUint32(at + 12, true);
    const size = view.getUint32(at + 16, true);
    if (flags & 1) continue;
    if ((flags & 0x2000) && view.getUint32(at + 28, true) !== 0xe48bff56) throw new Error("The Songboard image isn’t for this board.");
    if (addr < 0x10000000 || addr + size > 0x10200000 || size > 476) throw new Error("The Songboard image is damaged.");
    const data = new Uint8Array(buffer, at + 32, size);
    for (let i = 0; i < size; ) {
      const base = (addr + i) & ~0xfff;
      if (!sectors.has(base)) sectors.set(base, new Uint8Array(4096).fill(0xff));
      const off = addr + i - base;
      const n = Math.min(size - i, 4096 - off);
      sectors.get(base).set(data.subarray(i, i + n), off);
      i += n;
    }
  }
  if (!sectors.size) throw new Error("The Songboard image is empty.");
  return [...sectors].sort((a, b) => a[0] - b[0]);
}

/** Raspberry Pi's PICOBOOT protocol, as picotool speaks it to the RP2040 boot ROM. */
class Picoboot {
  constructor(device) {
    this.device = device;
    this.token = 1;
  }

  async open() {
    await this.device.open();
    if (!this.device.configuration) await this.device.selectConfiguration(1);
    const iface = this.device.configuration.interfaces.find((i) => i.alternates[0].interfaceClass === 0xff);
    if (!iface) throw new Error("This board’s bootloader doesn’t offer flashing over USB.");
    this.iface = iface.interfaceNumber;
    await this.device.claimInterface(this.iface);
    const endpoints = iface.alternates[0].endpoints;
    this.in = endpoints.find((e) => e.direction === "in").endpointNumber;
    this.out = endpoints.find((e) => e.direction === "out").endpointNumber;
    await this.device.controlTransferOut({ requestType: "vendor", recipient: "interface", request: 0x41, value: 0, index: this.iface });
  }

  async command(id, args = [], data = null) {
    const cmd = new DataView(new ArrayBuffer(32));
    cmd.setUint32(0, 0x431fd10b, true);
    cmd.setUint32(4, this.token++, true);
    cmd.setUint8(8, id);
    cmd.setUint8(9, args.length * 4);
    cmd.setUint32(12, data ? data.length : 0, true);
    args.forEach((value, i) => cmd.setUint32(16 + i * 4, value, true));
    await this.device.transferOut(this.out, cmd.buffer);
    if (data) await this.device.transferOut(this.out, data);
    const ack = await this.device.transferIn(this.in, 64);
    if (ack.status !== "ok") throw new Error("The board’s bootloader refused a command.");
  }

  async flash(sectors, progress) {
    // Exclusive access, ejecting the RPI-RP2 drive so nothing else writes.
    const exclusive = new DataView(new ArrayBuffer(32));
    exclusive.setUint32(0, 0x431fd10b, true);
    exclusive.setUint32(4, this.token++, true);
    exclusive.setUint8(8, 0x01);
    exclusive.setUint8(9, 1);
    exclusive.setUint8(16, 2);
    await this.device.transferOut(this.out, exclusive.buffer);
    await this.device.transferIn(this.in, 64);
    await this.command(0x06); // leave execute-in-place so flash can be written
    for (let i = 0; i < sectors.length; i++) {
      const [addr, data] = sectors[i];
      await this.command(0x03, [addr, 4096]); // erase
      await this.command(0x05, [addr, 4096], data); // write
      progress((i + 1) / sectors.length);
    }
  }

  async reboot() {
    try { await this.command(0x02, [0, 0x20042000, 500]); } catch {}
    try { await this.device.close(); } catch {}
  }
}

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
  const dlg = h("dialog", { class: "dlg songboard-install", "aria-label": "Set up a Songboard" },
    h("div", { class: "dlg-head" }, h("h2", {}, "Set up a Songboard")), body, foot);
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
  const message = h("p", { role: "status" });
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

  function start() {
    say("");
    fill(body,
      h("p", {}, "Plug the Songboard into this computer with a USB data cable, choose Connect, and pick the board. A new board is listed as “RP2 Boot”."),
      h("p", { class: "muted" }, "Trill installs Songboard on it, then asks for your Wi-Fi details and which player it follows."),
      message);
    fill(foot, btn("Cancel", close, "btn quiet"), btn("Connect", step(async () => {
      const device = await navigator.usb.requestDevice({ filters: [{ vendorId: RPI }] });
      if (device.productId === RP2_BOOT) await flash(device);
      else running();
    })));
  }

  // The board already runs MicroPython: change its settings, or reinstall.
  function running() {
    fill(body, h("p", {}, "This board is already running. Choose Continue and pick it again, so Trill can talk to it."), message);
    fill(foot, btn("Cancel", close, "btn quiet"), btn("Continue", step(async () => {
      await openSerial(await navigator.serial.requestPort({ filters: [{ usbVendorId: RPI }] }));
      const board = await probe();
      if (!board.songboard) return reinstall();
      fill(body, h("p", {}, "This board already has Songboard. You can change its settings, or reinstall it from scratch."), message);
      fill(foot, btn("Cancel", close, "btn quiet"), btn("Reinstall", step(reinstall), "btn quiet"),
        btn("Change settings", step(async () => details(board))));
    })));
  }

  async function reinstall() {
    await repl.bootloader();
    await repl.close();
    repl = null;
    fill(body, h("p", {}, "The board has restarted ready for installing. Choose Continue and pick “RP2 Boot”."), message);
    fill(foot, btn("Cancel", close, "btn quiet"), btn("Continue", step(async () => {
      await flash(await navigator.usb.requestDevice({ filters: [{ vendorId: RPI, productId: RP2_BOOT }] }));
    })));
  }

  async function loadImage() {
    if (image) return image;
    const reply = await webFetch("/api/songboards/image");
    if (!reply.ok) throw new Error((await reply.json().catch(() => ({}))).error || "Couldn’t get the Songboard image from Trill.");
    image = await reply.arrayBuffer();
    return image;
  }

  async function flash(device) {
    fill(body, h("p", {}, "Keep the board plugged in until this finishes."), progress, message);
    fill(foot, btn("Cancel", close, "btn quiet"));
    fill(progress);
    const picoboot = new Picoboot(device);
    try {
      mark("Getting Songboard from Trill…");
      const sectors = uf2Sectors(await loadImage());
      const writing = mark("Installing MicroPython and Songboard…");
      try {
        await picoboot.open();
      } catch (error) {
        failed();
        return byHand(error);
      }
      await picoboot.flash(sectors, (part) => { writing.textContent = `Installing MicroPython and Songboard… ${Math.round(part * 100)}%`; });
      await picoboot.reboot();
      mark("Waiting for the board to restart…");
      await afterFlash();
    } catch (error) {
      failed();
      await picoboot.reboot();
      say(error.message || String(error), true);
      fill(foot, btn("Close", close, "btn quiet"), btn("Try again", () => start()));
    }
  }

  // WebUSB couldn't open the bootloader (on Linux, usually a missing udev
  // rule). The same image can be copied onto the RPI-RP2 drive instead.
  function byHand(error) {
    const linux = /Linux/.test(navigator.userAgent) && !/Android/.test(navigator.userAgent);
    const url = URL.createObjectURL(new Blob([image], { type: "application/octet-stream" }));
    fill(body,
      h("p", {}, `This browser couldn’t open the board’s bootloader (${error.message}).`),
      linux ? h("p", {}, "On Linux, let your browser use Raspberry Pi boards with a udev rule, then unplug the board, plug it back in and try again:",
        h("pre", {}, `echo '${UDEV}' | sudo tee /etc/udev/rules.d/60-raspberry-pi.rules\nsudo udevadm control --reload && sudo udevadm trigger`)) : null,
      h("p", {}, linux ? "Or install by hand: " : "Install by hand instead: ",
        h("a", { href: url, download: "songboard.uf2" }, "download songboard.uf2"),
        " and drag it onto the RPI-RP2 drive. The board restarts by itself when the copy finishes. Then choose Continue."),
      message);
    fill(foot, btn("Cancel", close, "btn quiet"), btn("Try again", () => start(), "btn quiet"),
      btn("Continue", step(async () => {
        await openSerial(await navigator.serial.requestPort({ filters: [{ usbVendorId: RPI }] }));
        details(await probe());
      })));
  }

  // After flashing, the board comes back as MicroPython's serial port. The
  // browser may already have permission for it; if not, ask.
  async function afterFlash() {
    for (let i = 0; i < 10; i++) {
      await sleep(1000);
      const port = (await navigator.serial.getPorts()).find((p) => p.getInfo().usbVendorId === RPI);
      if (port) {
        try {
          await openSerial(port);
          return details(await probe());
        } catch {
          await repl?.close();
          repl = null;
        }
      }
    }
    progress.querySelector("li.on")?.classList.replace("on", "done");
    fill(body, h("p", {}, "Songboard is installed. Choose Continue and pick the board once more, so Trill can give it its settings."), progress, message);
    fill(foot, btn("Cancel", close, "btn quiet"), btn("Continue", step(async () => {
      await openSerial(await navigator.serial.requestPort({ filters: [{ usbVendorId: RPI }] }));
      details(await probe());
    })));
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
    if (!board.songboard) {
      say("Songboard isn’t on this board. Start again to install it.", true);
      fill(foot, btn("Close", close, "btn quiet"), btn("Start again", () => start()));
      return;
    }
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
        h("label", { class: "field" }, h("span", {}, "Port"), port)),
      message);
    fill(body, form);
    fill(foot, btn("Cancel", close, "btn quiet"), h("button", { class: "btn", type: "submit", form: form.id }, "Finish"));
    name.focus();
    name.select();
  }

  async function configure(board, input) {
    say("");
    fill(body, h("p", {}, "Keep the board plugged in until this finishes."), progress, message);
    fill(foot, btn("Cancel", close, "btn quiet"));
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
    }
  }
}
