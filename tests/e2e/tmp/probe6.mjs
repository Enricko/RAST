// Probe 6: validate CDP websocket byte counters, screencast distinct-frame FPS, small-clip input latency.
import { readFileSync } from "node:fs";
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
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
const login = async (user, pass) => {
  const r = await fetch(`${BASE}/api/auth/login`, { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ username: user, password: pass }) });
  return { json: await r.json(), cookies: r.headers.getSetCookie?.() ?? [] };
};
const alice = await login("t-alice", values["t-alice"]);
const cookieStr = alice.cookies.map((r) => r.split(";")[0]).join("; ");
const csrf = alice.json.csrfToken;
const api = (p, m = "GET") => fetch(`${BASE}${p}`, { method: m, headers: { Cookie: cookieStr, "X-CSRF-Token": csrf } });
await api("/api/linux-apps/session/close", "POST").catch(() => {});
await new Promise((r) => setTimeout(r, 2500));

const html = readFileSync("/home/lufria/RAST/tests/e2e/perf/bench-page.html", "utf8");
const server = createServer((req, res) => { res.writeHead(200, { "Content-Type": "text/html" }); res.end(html); });
await new Promise((r) => server.listen(8799, "127.0.0.1", r));

const browser = await chromium.launch({ headless: true, executablePath: "/home/lufria/.cache/ms-playwright/chromium-1248/chrome-linux64/chrome", args: ["--no-sandbox", "--disable-gpu", "--disable-dev-shm-usage", "--disable-background-timer-throttling", "--disable-renderer-backgrounding"] });
const context = await browser.newContext({ viewport: { width: 1480, height: 920 }, ignoreHTTPSErrors: true });
const u = new URL(BASE);
await context.addCookies(alice.cookies.map((raw) => { const pair = raw.split(";")[0]; const i = pair.indexOf("="); return { name: pair.slice(0, i), value: pair.slice(i + 1), domain: u.hostname, path: "/", secure: true, sameSite: "Lax" }; }));
const page = await context.newPage();
await page.goto(`${BASE}/`, { waitUntil: "domcontentloaded" });
await page.waitForSelector(".taskbar", { timeout: 30000 });
await page.waitForTimeout(2000);

// CDP: network + screencast
const cdp = await context.newCDPSession(page);
await cdp.send("Network.enable").catch((e) => console.log("net err", String(e)));
let wsIn = { frames: 0, chars: 0 };
let wsOut = { frames: 0, chars: 0 };
cdp.on("Network.webSocketFrameReceived", (e) => { wsIn.frames += 1; wsIn.chars += (e.response?.payloadData ?? "").length; });
cdp.on("Network.webSocketFrameSent", (e) => { wsOut.frames += 1; wsOut.chars += (e.response?.payloadData ?? "").length; });
const castFrames = [];
cdp.on("Page.screencastFrame", (f) => { castFrames.push({ ts: f.metadata.timestamp, at: Date.now(), data: f.data }); cdp.send("Page.screencastFrameAck", { sessionId: f.sessionId }).catch(() => {}); });
await cdp.send("Page.startScreencast", { format: "jpeg", quality: 60, maxWidth: 1480, maxHeight: 920, everyNthFrame: 1 }).catch((e) => console.log("cast err", String(e)));

const t0 = Date.now();
await page.locator(".taskbar-start").click();
await page.waitForSelector(".start-menu", { timeout: 10000 });
await page.locator(".start-menu .menu-app", { hasText: "Google Chrome" }).first().click();
while (Date.now() - t0 < 180000) {
  const ok = await page.evaluate(() => {
    const w = [...document.querySelectorAll(".window[data-window-id]")].find((el) => /^linux:/.test(el.dataset.appId));
    const RN = document.querySelector("iframe.linux-native-session-frame")?.contentWindow?.RASTNative;
    return Boolean(w) && Boolean(RN?.ready);
  });
  if (ok) break;
  await page.waitForTimeout(150);
}
console.log("launch ms:", Date.now() - t0);
await page.waitForTimeout(2000);
await page.evaluate(() => {
  const RN = document.querySelector("iframe.linux-native-session-frame").contentWindow.RASTNative;
  const w = RN.windows()[0];
  RN.resizeWindow(w.wid, { width: 1440, height: 860 });
});
await page.waitForTimeout(2000);
const wbox = await page.evaluate(() => { const el = [...document.querySelectorAll(".window[data-window-id]")].find((w) => /^linux:/.test(w.dataset.appId)); const r = el.getBoundingClientRect(); return { x: r.x, y: r.y, w: r.width, h: r.height }; });
console.log("wbox:", wbox);
await page.mouse.click(wbox.x + wbox.w / 2, wbox.y + 30);
await page.waitForTimeout(400);
await page.keyboard.press("Control+KeyL");
await page.waitForTimeout(250);
await page.keyboard.type("http://127.0.0.1:8799/?mode=type", { delay: 8 });
await page.keyboard.press("Enter");
await page.waitForTimeout(5000);
console.log("after nav ws counters:", JSON.stringify({ wsIn, wsOut }), "castFrames:", castFrames.length);

// small-clip input latency (swatch at page top-left of window content)
const clip = { x: wbox.x + 4, y: wbox.y + 4, width: 220, height: 120 };
const shots = [];
for (let i = 0; i < 12; i += 1) {
  const base = await page.screenshot({ clip, animations: "disabled" });
  await page.waitForTimeout(120);
  const tKey = Date.now();
  const tShot = performance.now();
  await page.keyboard.press("KeyA");
  let ms = null; let polls = 0; let pollMs = 0;
  for (let p = 0; p < 120; p += 1) {
    const s = performance.now();
    const cur = await page.screenshot({ clip, animations: "disabled" });
    pollMs += performance.now() - s; polls += 1;
    if (!cur.equals(base)) { ms = Date.now() - tKey; break; }
  }
  shots.push({ ms, polls, avgPollMs: polls ? pollMs / polls : null });
  await page.waitForTimeout(150);
}
console.log("input latency samples:", JSON.stringify(shots));

// scroll page: navigate & measure screencast distinct frames + ws bytes
await page.keyboard.press("Control+KeyL");
await page.waitForTimeout(250);
await page.keyboard.type("http://127.0.0.1:8799/?mode=scroll", { delay: 8 });
await page.keyboard.press("Enter");
await page.waitForTimeout(5000);
const wsBefore = { ...wsIn, outChars: wsOut.chars, outFrames: wsOut.frames };
const castBefore = castFrames.length;
const scrollStart = Date.now();
for (let i = 0; i < 24; i += 1) { await page.mouse.wheel(0, 260); await new Promise((r) => setTimeout(r, 55)); }
const scrollMs = Date.now() - scrollStart;
await page.waitForTimeout(900);
const scrolled = castFrames.slice(castBefore);
const hashes = new Set(scrolled.map((f) => createHash("md5").update(f.data).digest("hex")));
const deltas = [];
for (let i = 1; i < scrolled.length; i += 1) deltas.push(Math.round((scrolled[i].ts - scrolled[i - 1].ts) * 1000));
console.log("scroll:", JSON.stringify({
  durationMs: scrollMs,
  frames: scrolled.length,
  distinct: hashes.size,
  fps: (hashes.size / scrollMs) * 1000,
  deltas: deltas.slice(0, 40),
  wsInDelta: wsIn.chars - wsBefore.chars,
  wsOutDelta: wsOut.chars - wsBefore.outChars,
}));

// xpra info frame counters
const session = await api("/api/linux-apps/session").then((r) => r.json());
const display = session?.session?.display;
try {
  const info = execFileSync("sudo", ["-n", "-u", "rast-u127", "env", "XDG_RUNTIME_DIR=/run/rast-linux/200127", "xpra", "info", "--socket-dir=/run/rast-linux/200127/sockets", `:${display}`], { encoding: "utf8", timeout: 30000, maxBuffer: 64 * 1024 * 1024 });
  const frames = info.split("\n").filter((l) => /total_frames|damage\.fps|damage\.target-latency|encoding\.pipeline_option|client-latency|ping_latency\.(50p|avg)/.test(l));
  console.log("xpra info frames:\n" + frames.join("\n"));
} catch (e) { console.log("xpra info err", String(e).slice(0, 200)); }
await api("/api/linux-apps/session/close", "POST").catch(() => {});
await page.waitForTimeout(1000);
await browser.close();
server.close();
