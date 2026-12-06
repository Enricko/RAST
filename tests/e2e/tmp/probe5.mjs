// Probe 5: screencast latency/FPS feasibility, bench page navigation, xpra info fields.
import { readFileSync, writeFileSync } from "node:fs";
import { execFileSync } from "node:child_process";
import { createServer } from "node:http";
import { chromium } from "playwright";

const BASE = "https://desktop.lufria.tech";
const values = {};
for (const line of readFileSync("/home/lufria/.config/rast-test/creds", "utf8").split("\n")) {
  const t = line.trim();
  if (!t || t.startsWith("#")) continue;
  const i = t.indexOf("=");
  if (i > 0) values[t.slice(0, i).trim()] = t.slice(i + 1).trim();
}
async function login(user, pass) {
  const r = await fetch(`${BASE}/api/auth/login`, { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ username: user, password: pass }) });
  return { status: r.status, json: await r.json().catch(() => null), cookies: r.headers.getSetCookie?.() ?? [] };
}
const alice = await login("t-alice", values["t-alice"]);
const cookieStr = alice.cookies.map((raw) => raw.split(";")[0]).join("; ");
const csrf = alice.json.csrfToken;
const api = (path, method = "GET") => fetch(`${BASE}${path}`, { method, headers: { Cookie: cookieStr, "X-CSRF-Token": csrf } });
await api("/api/linux-apps/session/close", "POST").catch(() => {});
await new Promise((r) => setTimeout(r, 3000));

// local bench server
const html = readFileSync("/home/lufria/RAST/tests/e2e/perf/bench-page.html", "utf8");
const server = createServer((req, res) => { res.writeHead(200, { "Content-Type": "text/html" }); res.end(html); });
await new Promise((resolve) => server.listen(8799, "127.0.0.1", resolve));
console.log("bench server on 8799");

const browser = await chromium.launch({ headless: true, executablePath: "/home/lufria/.cache/ms-playwright/chromium-1248/chrome-linux64/chrome", args: ["--no-sandbox", "--disable-gpu", "--disable-dev-shm-usage", "--disable-background-timer-throttling", "--disable-renderer-backgrounding"] });
const context = await browser.newContext({ viewport: { width: 1480, height: 920 }, ignoreHTTPSErrors: true });
const u = new URL(BASE);
await context.addCookies(alice.cookies.map((raw) => { const pair = raw.split(";")[0]; const i = pair.indexOf("="); return { name: pair.slice(0, i), value: pair.slice(i + 1), domain: u.hostname, path: "/", secure: true, sameSite: "Lax" }; }));
const page = await context.newPage();
page.setDefaultTimeout(30000);
await page.goto(`${BASE}/`, { waitUntil: "domcontentloaded" });
await page.waitForSelector(".taskbar", { timeout: 30000 });
await page.waitForTimeout(2000);

const t0 = Date.now();
await page.locator(".taskbar-start").click();
await page.waitForSelector(".start-menu", { timeout: 10000 });
await page.locator(".start-menu .menu-app", { hasText: "Google Chrome" }).first().click();
let adoptedAt = null;
while (Date.now() - t0 < 180000) {
  const s = await page.evaluate(() => {
    const wins = [...document.querySelectorAll(".window[data-window-id]")].map((el) => el.dataset.appId);
    const frameEl = document.querySelector("iframe.linux-native-session-frame");
    let RN = null; try { RN = frameEl?.contentWindow?.RASTNative ?? null; } catch {}
    return { wins, shimReady: RN?.ready ?? false };
  });
  if (s.wins.some((id) => id && /^linux:/.test(id))) { adoptedAt = Date.now(); break; }
  await page.waitForTimeout(100);
}
console.log("adopted after", adoptedAt - t0, "ms; wall", Date.now() - t0);
await page.waitForTimeout(2000);

// resize remote window via shim
const resized = await page.evaluate(() => {
  const frameEl = document.querySelector("iframe.linux-native-session-frame");
  const RN = frameEl.contentWindow.RASTNative;
  const win = RN.windows()[0];
  const ok = RN.resizeWindow(win.wid, { width: 1440, height: 860 });
  return { ok, wid: win.wid };
});
console.log("resize:", resized);
await page.waitForTimeout(2500);

// click into window, navigate to bench page
const wbox = await page.evaluate(() => {
  const el = [...document.querySelectorAll(".window[data-window-id]")].find((w) => /^linux:/.test(w.dataset.appId));
  const r = el.getBoundingClientRect();
  return { x: r.x, y: r.y, w: r.width, h: r.height };
});
console.log("window box after resize:", wbox);
await page.mouse.click(wbox.x + wbox.w * 0.5, wbox.y + 40);
await page.waitForTimeout(500);
await page.keyboard.press("Control+KeyL");
await page.waitForTimeout(300);
await page.keyboard.type("http://127.0.0.1:8799/?mode=type", { delay: 12 });
await page.keyboard.press("Enter");
await page.waitForTimeout(6000);
await page.screenshot({ path: "/home/lufria/RAST/tests/e2e/tmp/probe5-page.png" });

// --- CDP screencast feasibility ---
const cdp = await context.newCDPSession(page);
const castFrames = [];
cdp.on("Page.screencastFrame", (frame) => {
  castFrames.push({ ts: frame.metadata.timestamp, at: Date.now(), bytes: frame.data.length, data: frame.data });
  cdp.send("Page.screencastFrameAck", { sessionId: frame.sessionId }).catch(() => {});
});
await cdp.send("Page.enable").catch(() => {});
await cdp.send("Page.startScreencast", { format: "jpeg", quality: 55, maxWidth: 1480, maxHeight: 920, everyNthFrame: 1 }).catch((e) => console.log("screencast err", String(e)));
const staticStart = Date.now();
await page.waitForTimeout(2000);
console.log("static 2s frames:", castFrames.length, castFrames.map((f) => ({ d: f.ts, at: f.at })).slice(-6));

// key → frame latency
const latencies = [];
for (let i = 0; i < 8; i += 1) {
  await page.waitForTimeout(250);
  const mark = castFrames.length;
  const tKey = Date.now();
  await page.keyboard.press("KeyA");
  const deadline = Date.now() + 3000;
  while (Date.now() < deadline) {
    await new Promise((r) => setTimeout(r, 5));
    const after = castFrames.slice(mark);
    if (after.length) {
      latencies.push({ arrivalMs: after[0].at - tKey, frameTsMs: Math.round(after[0].ts * 1000), delta: Math.round(after[0].ts * 1000) - tKey, frames: after.length });
      break;
    }
  }
  await page.waitForTimeout(300);
}
console.log("screencast key latencies:", JSON.stringify(latencies));

// scroll FPS via screencast
const scrollMark = castFrames.length;
const scrollStart = Date.now();
for (let i = 0; i < 20; i += 1) { await page.mouse.wheel(0, 240); await new Promise((r) => setTimeout(r, 60)); }
const scrollMs = Date.now() - scrollStart;
await page.waitForTimeout(800);
const scrollFrames = castFrames.slice(scrollMark);
console.log("scroll: frames", scrollFrames.length, "in", scrollMs, "ms →", ((scrollFrames.length / scrollMs) * 1000).toFixed(1), "fps");
if (scrollFrames.length > 1) {
  const deltas = scrollFrames.slice(1).map((f, i) => Math.round((f.ts - scrollFrames[i].ts) * 1000)).filter((d) => d > 0);
  console.log("scroll frame deltas ms:", JSON.stringify(deltas.slice(0, 40)));
}
await page.screenshot({ path: "/home/lufria/RAST/tests/e2e/tmp/probe5-scrolled.png" });

// screenshot roundtrip
const tShot = Date.now();
for (let i = 0; i < 10; i += 1) await page.screenshot({ clip: { x: wbox.x, y: wbox.y, width: 300, height: 200 } });
console.log("screenshot roundtrip ms:", (Date.now() - tShot) / 10);

// xpra info dump for encoding/bandwidth/latency keys
const session = await api("/api/linux-apps/session").then((r) => r.json());
const display = session?.session?.display;
console.log("display:", display);
try {
  const info = execFileSync("sudo", ["-n", "-u", "rast-u127", "env", "XDG_RUNTIME_DIR=/run/rast-linux/200127", "xpra", "info", "--socket-dir=/run/rast-linux/200127/sockets", `:${display}`], { encoding: "utf8", timeout: 30000, maxBuffer: 64 * 1024 * 1024 });
  writeFileSync("/home/lufria/RAST/tests/e2e/tmp/xpra-info.txt", info);
  const wanted = info.split("\n").filter((l) => /^(encoding|encoders|bandwidth|latency|client\.0\.(encoding|latency|bandwidth|connection\.(latency|bandwidth|output|input\.packetcount|input\.bytes|stats)|batch\.(delay|expire|max-delay|min-delay|normalized|locked))|session\.(encoding|bandwidth|latency)|window\.|state\b|screen|display|server\.)/i.test(l));
  console.log("xpra info selected lines:\n" + wanted.slice(0, 120).join("\n"));
} catch (e) { console.log("xpra info err", String(e).slice(0, 400)); }

// journal for the session log
try {
  const j = execFileSync("sudo", ["-n", "journalctl", "-u", "rast-xpra-u127", "-n", "200", "--no-pager"], { encoding: "utf8", timeout: 15000 });
  const lines = j.split("\n").filter((l) => /encod|codec|scal|batch|quality|speed|pixel|region|webp|h264|jpeg/i.test(l)).slice(-25);
  console.log("journal encoding lines:\n" + lines.join("\n"));
} catch (e) { console.log("journal err", String(e).slice(0, 300)); }

await api("/api/linux-apps/session/close", "POST").catch(() => {});
await page.waitForTimeout(1500);
await browser.close();
server.close();
