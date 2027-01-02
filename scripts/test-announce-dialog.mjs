// Started by `test-announcements.py --browser`: uses the announcement dialog in
// Chromium, with a stand-in microphone, by touch on a narrow phone and by
// mouse and keyboard on a desktop.
import { createRequire } from "node:module";
const { chromium } = createRequire(process.env.NODE_PATH ? process.env.NODE_PATH + "/" : import.meta.url)("playwright-core");

const [base, cookie, A, B] = process.argv.slice(2);
const [name, value] = cookie.split("=");
let failed = 0;
const check = (what, ok, detail = "") => { if (!ok) failed++; console.log(`  ${ok ? "PASS" : "FAIL"}  ${what}${detail === "" ? "" : `  (${JSON.stringify(detail)})`}`); };
const sleep = (ms) => new Promise((done) => setTimeout(done, ms));

const browser = await chromium.launch({ args: ["--use-fake-ui-for-media-stream", "--use-fake-device-for-media-stream"] });
for (const [label, options] of [
  ["narrow phone", { viewport: { width: 340, height: 660 }, hasTouch: true, isMobile: true }],
  ["desktop", { viewport: { width: 1280, height: 860 } }],
]) {
  console.log(label);
  const touch = !!options.hasTouch;
  const context = await browser.newContext(options);
  await context.addCookies([{ name, value, url: base }]);
  const page = await context.newPage(), cdp = await context.newCDPSession(page);
  const errors = [], sent = [];
  page.on("pageerror", (e) => errors.push(e.message));
  let breaks = false, maxSecs = null, crowd = false;
  await page.route("**/api/announce", async (route) => {
    const request = route.request();
    if (request.method() === "GET") {
      const reply = await route.fetch(), body = await reply.json();
      if (maxSecs) body.max_secs = maxSecs;
      // A houseful, to see that the talk button stays on screen.
      if (crowd) for (let i = 0; i < 9; i++) body.players.push({ id: `extra${i}`, name: `Extra player number ${i}`, on: i % 2 > 0, with: [], away: i === 3, rule: null });
      return route.fulfill({ response: reply, json: body });
    }
    if (breaks) return route.abort();
    const reply = await route.fetch();
    sent.push({ asked: request.postDataJSON(), reply: await reply.json() });
    return route.fulfill({ response: reply });
  });
  const menu = async (shown) => { if (await page.evaluate(() => document.querySelector(".announce-players").matches(":popover-open")) !== shown) await page.click(".announce-to"); };
  const choose = async (id, on) => { await menu(true); await page.evaluate(([i, v]) => { const b = document.querySelector(`.announce-players input[value="${i}"]`); if (b.checked !== v) b.click(); }, [id, on]); await menu(false); };
  const close = async () => { await page.keyboard.press("Escape"); await page.waitForSelector(".announce-dlg", { state: "detached" }); };
  const open = async () => {
    await page.click("#announce-btn");
    await page.waitForSelector(".announce-dlg[open]");
    await page.evaluate(() => { for (const b of document.querySelectorAll(".announce-players input:checked")) b.click(); });
  };
  const box = (id) => page.locator(`.announce-players input[value="${id}"]`);
  const status = () => page.evaluate(() => `${document.querySelector(".talk-hint").textContent} ${document.querySelector("#toast").textContent}`);
  const says = (text) => page.waitForFunction((t) => `${document.querySelector(".talk-hint")?.textContent} ${document.querySelector("#toast").textContent}`.includes(t), text, { timeout: 8000 }).then(() => true, () => false);
  const middle = async (selector) => { const r = await page.locator(selector).boundingBox(); return { x: r.x + r.width / 2, y: r.y + r.height / 2 }; };
  let at = null;
  const press = async (p) => { at = p; if (touch) await cdp.send("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: [p] }); else { await page.mouse.move(p.x, p.y); await page.mouse.down(); } };
  const move = async (p) => { for (let i = 1; i <= 5; i++) { const q = { x: at.x + (p.x - at.x) * i / 5, y: at.y + (p.y - at.y) * i / 5 }; if (touch) await cdp.send("Input.dispatchTouchEvent", { type: "touchMove", touchPoints: [q] }); else await page.mouse.move(q.x, q.y); } at = p; };
  const release = () => (touch ? cdp.send("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] }) : page.mouse.up());
  const state = () => page.getAttribute(".talk", "data-state");
  const count = async (n) => { for (let i = 0; i < 40 && sent.length < n; i++) await sleep(100); await sleep(200); return sent.length; };

  await page.goto(base + "/");
  await page.waitForSelector("#announce-btn:not([hidden])");
  await open();

  await menu(true);
  const layout = await page.evaluate(() => {
    const dlg = document.querySelector(".announce-dlg"), body = dlg.querySelector(".dlg-body");
    const rows = [...dlg.querySelectorAll(".announce-players label")].map((l) => { const r = l.getBoundingClientRect(); return { x: r.x, y: r.y, h: r.height, w: r.width, cut: l.scrollWidth > l.clientWidth + 1 || l.querySelector("span").offsetHeight > l.clientHeight }; });
    const talk = dlg.querySelector(".talk-btn").getBoundingClientRect();
    return { rows, wide: body.scrollWidth > body.clientWidth, talkSeen: talk.bottom <= innerHeight, text: dlg.querySelector(".announce-players").innerText };
  });
  check("rows are easy to tap, and nothing is cut off", layout.rows.every((r) => r.h >= 44 && !r.cut) && !layout.wide);
  check("the sleep timer is shown", layout.text.includes("sleep timer"));
  check("the talk button is on screen", layout.talkSeen);
  check("the long name is there in full", layout.text.includes("SyncTestB in the upstairs study"));
  await menu(false);
  await close();
  crowd = true; await open(); crowd = false; await menu(true);
  const many = await page.evaluate(() => {
    const talk = document.querySelector(".talk-btn").getBoundingClientRect(), list = document.querySelector(".announce-players");
    return { talkEnds: Math.round(talk.bottom), foot: Math.round(document.querySelector(".announce-dlg").getBoundingClientRect().bottom), cut: [...list.querySelectorAll("label")].some((l) => l.scrollWidth > l.clientWidth + 1 || l.querySelector("span").offsetHeight > l.clientHeight), away: list.innerText.includes("Away from home"), off: list.innerText.includes("Off: this wakes it") };
  });
  check("eleven players: the talk button is still in the window", many.talkEnds <= many.foot, many);
  check("away and off are shown, and nothing is cut off", many.away && many.off && !many.cut);
  await menu(false);
  await close();
  await open();

  const button = await middle(".talk-btn");
  await press(button); await sleep(500);
  check("no players: says so, and doesn't record", (await status()).includes("Choose a player") && (await state()) === "");
  await release();

  await choose(A, true);
  await press(button); await says("Recording"); await sleep(900);
  check("holding records", (await state()) === "on");
  await move({ x: button.x - 150 > 5 ? button.x - 150 : 5, y: button.y + 90 }); await sleep(300);
  check("sliding off carries on recording", (await state()) === "on");
  await release();
  check("letting go sends", (await count(1)) === 1 && await says("Sent to SyncTestA"), await status());
  check("a recording, to the chosen player", sent[0]?.asked.audio?.length > 20000 && JSON.stringify(sent[0].asked.players) === JSON.stringify([A]) && !sent[0].reply.error);
  check("the dialog stays open, with the player chosen", await page.isVisible(".announce-dlg") && await box(A).isChecked());

  await press(button); await says("Recording"); await sleep(700);
  await move(await middle(".talk-bin")); await sleep(150);
  check("the bin lights up", (await state()) === "drop");
  await move(button); await sleep(150);
  check("and goes out again", (await state()) === "on");
  await move(await middle(".talk-bin")); await release(); await sleep(800);
  check("letting go over the bin discards", sent.length === 1 && (await status()).includes("Discarded") && await page.isVisible(".announce-dlg"));

  await press(button); await sleep(60); await release(); await sleep(900);
  check("a short tap sends nothing", sent.length === 1 && (await status()).includes("Keep holding"), await status());

  if (touch) {
    await press(button); await says("Recording"); await sleep(700);
    await cdp.send("Input.dispatchTouchEvent", { type: "touchCancel", touchPoints: [] }); await sleep(700);
    check("a cancelled touch discards", sent.length === 1 && (await status()).includes("Discarded"), await status());
  }
  await press(button); await says("Recording"); await sleep(700);
  await page.evaluate(() => { Object.defineProperty(document, "hidden", { value: true, configurable: true }); document.dispatchEvent(new Event("visibilitychange")); delete document.hidden; });
  await release(); await sleep(700);
  check("going into the background discards", sent.length === 1 && (await status()).includes("Discarded"), await status());

  breaks = true;
  await press(button); await says("Recording"); await sleep(700); await release();
  check("a failed recording is kept", await says("Not sent") && await page.isVisible(".announce-kept > div"));
  breaks = false;
  await page.click(".announce-kept .btn:not(.quiet)");
  check("and Retry sends it", (await count(2)) === 2 && await says("Sent to") && !(await page.isVisible(".announce-kept > div")));

  await page.fill(".announce-dlg textarea", "Dinner");
  breaks = true;
  await page.click(".announce-acts .btn:last-child");
  check("failed text is kept", await says("Not sent") && (await page.inputValue(".announce-dlg textarea")) === "Dinner", await status());
  breaks = false;
  await page.click(".announce-acts .btn:last-child");
  check("sent text is cleared, and the dialog stays", (await count(3)) === 3 && await says("Sent to") && (await page.inputValue(".announce-dlg textarea")) === "" && await box(A).isChecked());

  await choose(A, false); await choose(B, true);
  await page.fill(".announce-dlg textarea", "Bed");
  await page.click(".announce-acts .btn:last-child");
  check("a player left alone is explained", (await count(4)) === 4 && (await page.textContent("#toast")).includes("sleep timer") && (await page.textContent("#toast")).includes("Announce anyway"));
  await page.click("#toast button");
  check("Announce anyway sends it", (await count(5)) === 5 && sent[4].asked.force === true && sent[4].reply.sent.length === 1);
  await choose(B, false); await choose(A, true);

  if (!touch) {
    await page.focus(".talk-btn");
    await page.keyboard.down("Space"); await says("Recording"); await sleep(700); await page.keyboard.up("Space");
    check("holding Space sends", (await count(6)) === 6);
    await page.keyboard.down("Space"); await says("Recording"); await sleep(600);
    await page.keyboard.press("Escape"); await sleep(500); await page.keyboard.up("Space"); await sleep(300);
    check("Escape discards, and leaves the dialog open", sent.length === 6 && await page.isVisible(".announce-dlg") && (await status()).includes("Discarded"), await status());
    await page.evaluate(() => document.querySelector(".talk-btn").click()); await says("Recording"); await sleep(700);
    check("a screen reader's press starts, and says how to send", (await page.getAttribute(".talk-btn", "aria-label")) === "Send recording");
    await page.evaluate(() => document.querySelector(".talk-btn").click());
    check("and its second press sends", (await count(7)) === 7);
  }

  await close();
  maxSecs = 2;
  await open(); await choose(A, true);
  const again = await middle(".talk-btn"), before = sent.length;
  await press(again);
  check("the longest message stops recording", await says("longest") && (await state()) === "full" && sent.length === before);
  await release();
  check("and is sent on letting go", (await count(before + 1)) === before + 1);
  check("no errors on the page", !errors.length, errors);
  await context.close();
  // An account may send ten a minute.
  if (touch) await sleep(61000);
}
await browser.close();
process.exit(failed ? 1 : 0);
