// Probe 4: wait for adopted Chrome window, inspect client/server_info, xpra info/log, pixel/canvas access.
import { readFileSync } from "node:fs";
import { execFileSync } from "node:child_process";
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

const browser = await chromium.launch({ headless: true, executablePath: "/home/lufria/.cache/ms-playwright/chromium-1248/chrome-linux64/chrome", args: ["--no-sandbox", "--disable-gpu", "--disable-dev-shm-usage", "--disable-background-timer-throttling", "--disable-renderer-backgrounding"] });
const context = await browser.newContext({ viewport: { width: 1480, height: 920 }, ignoreHTTPSErrors: true });
const u = new URL(BASE);
await context.addCookies(alice.cookies.map((raw) => { const pair = raw.split(";")[0]; const i = pair.indexOf("="); return { name: pair.slice(0, i), value: pair.slice(i + 1), domain: u.hostname, path: "/", secure: true, sameSite: "Lax" }; }));
const page = await context.newPage();
page.setDefaultTimeout(30000);
await page.goto(`${BASE}/`, { waitUntil: "domcontentloaded" });
await page.waitForSelector(".taskbar", { timeout: 30000 });
await page.waitForTimeout(2500);

const t0 = Date.now();
await page.locator(".taskbar-start").click();
await page.waitForSelector(".start-menu", { timeout: 10000 });
await page.locator(".start-menu .menu-app", { hasText: "Google Chrome" }).first().click();

let startingAt = null;
let adoptedAt = null;
let shimReadyAt = null;
while (Date.now() - t0 < 180000) {
  const s = await page.evaluate(() => {
    const wins = [...document.querySelectorAll(".window[data-window-id]")].map((el) => el.dataset.appId);
    const frameEl = document.querySelector("iframe.linux-native-session-frame");
    let RN = null;
    try { RN = frameEl?.contentWindow?.RASTNative ?? null; } catch {}
    const winIds = RN?.windows?.().map((w) => w.wid) ?? [];
    return { wins, shimReady: RN?.ready ?? false, shimWinIds: winIds, clientConnected: RN?.client?.connected ?? false };
  });
  if (s.wins.some((id) => id && id.startsWith("linuxnative-starting")) && startingAt === null) startingAt = Date.now();
  if (s.wins.some((id) => id && id.startsWith("linux:") && id.split(":").length >= 3) && adoptedAt === null) adoptedAt = Date.now();
  if (s.shimReady && shimReadyAt === null) shimReadyAt = Date.now();
  if (adoptedAt && shimReadyAt) break;
  await page.waitForTimeout(100);
}
console.log("timings: starting=%s adopted=%s shimReady=%s (click→)", startingAt ? startingAt - t0 : null, adoptedAt ? adoptedAt - t0 : null, shimReadyAt ? shimReadyAt - t0 : null);
await page.waitForTimeout(3000);

const inspect = await page.evaluate(() => {
  const frameEl = document.querySelector("iframe.linux-native-session-frame");
  const RN = frameEl?.contentWindow?.RASTNative ?? null;
  const client = RN?.client ?? null;
  const out = { frameSrc: frameEl?.src, shim: RN ? { v: RN.version, ready: RN.ready, windows: RN.windows() } : null };
  if (client) {
    out.clientKeys = Object.keys(client).filter((k) => /encod|qual|speed|batch|latency|load|info|packet|frame|bandwidth|bitrate|ping|bit/i.test(k));
    out.client = {
      connected: client.connected, encoding: client.encoding, quality: client.quality, speed: client.speed,
      batch_delay: client.batch_delay, batch_max_delay: client.batch_max_delay,
      client_ping_latency: client.client_ping_latency, server_ping_latency: client.server_ping_latency,
      server_load: client.server_load, server_version: client.server_version,
      server_platform: client.server_platform, session_name: client.session_name,
      server_last_info: client.server_last_info ?? null,
    };
  }
  out.rastWindows = [...document.querySelectorAll(".window[data-window-id]")].map((el) => ({
    id: el.dataset.windowId, appId: el.dataset.appId, title: el.querySelector(".win-title")?.textContent?.trim(),
    canvases: [...el.querySelectorAll("canvas")].map((c) => ({ w: c.width, h: c.height, cls: c.className })),
    bodyHtml: (el.querySelector(".win-body")?.innerHTML ?? "").slice(0, 600),
  }));
  // pixel access test on adopted canvases
  out.pixelTest = [];
  for (const el of document.querySelectorAll(".window[data-window-id] canvas")) {
    try {
      const ctx = el.getContext("2d");
      if (!ctx) { out.pixelTest.push({ ok: false, why: "no-2d" }); continue; }
      const data = ctx.getImageData(0, 0, Math.min(20, el.width), Math.min(20, el.height)).data;
      out.pixelTest.push({ ok: true, sample: Array.from(data.slice(0, 16)) });
    } catch (e) { out.pixelTest.push({ ok: false, why: String(e).slice(0, 120) }); }
  }
  return out;
});
console.log("inspect:", JSON.stringify(inspect, null, 1).slice(0, 15000));

// session facts + xpra info/log while the session is alive
const session = await api("/api/linux-apps/session").then((r) => r.json());
const display = session?.session?.display;
console.log("display:", display, "sessionId:", session?.session?.id);
for (const [label, cmd] of [
  ["xpra info as rast-u127", ["-n", "-u", "rast-u127", "env", "XDG_RUNTIME_DIR=/run/rast-linux/200127", "xpra", "info", "--socket-dir=/run/rast-linux/200127/sockets", `:${display}`]],
  ["xpra info xpra/run-xpra", ["-n", "-u", "rast-u127", "env", "XDG_RUNTIME_DIR=/run/rast-linux/200127", "xpra", "info", `--socket-dir=/run/rast-linux/200127/xpra/${display}`, `:${display}`]],
  ["ls run dir", ["-n", "ls", "-la", "/run/rast-linux/200127/"]],
  ["xpra.log tail", ["-n", "tail", "-n", "30", "/run/rast-linux/200127/xpra.log"]],
]) {
  try {
    const out = execFileSync("sudo", cmd, { encoding: "utf8", timeout: 20000, stdio: ["ignore", "pipe", "pipe"] });
    const lines = out.split("\n");
    const interesting = lines.filter((l) => /encod|qual|speed|batch|bandwidth|bitrate|latency|frame|codec|scal|region|pixel|dpi|state|version|display|screen|client\.|session\./i.test(l)).slice(0, 80);
    console.log(`--- ${label} --- (${out.length} bytes, ${lines.length} lines)`);
    console.log((interesting.length ? interesting : lines.slice(0, 25)).join("\n").slice(0, 6000));
  } catch (e) { console.log(`--- ${label} ERR ---`, String(e).slice(0, 400)); }
}

// basic key→pixel latency samples: press letters in Chrome (new tab), screenshot clip poll
const box = await page.evaluate(() => {
  const el = document.querySelector(".window[data-window-id]");
  const r = el.getBoundingClientRect();
  return { x: r.x, y: r.y, width: r.width, height: r.height };
});
console.log("window box:", box);
const clip = { x: box.x, y: box.y + 60, width: Math.min(box.width - 20, 1000), height: 420 };
for (let i = 0; i < 5; i += 1) {
  const base = await page.screenshot({ clip, animations: "disabled" });
  await page.mouse.click(box.x + box.width / 2, box.y + 120);
  await page.waitForTimeout(100);
  const t1 = Date.now();
  await page.keyboard.press("KeyA");
  let ms = null;
  for (let p = 0; p < 100; p += 1) {
    const cur = await page.screenshot({ clip, animations: "disabled" });
    if (!cur.equals(base)) { ms = Date.now() - t1; break; }
  }
  console.log("input sample:", ms, "ms (screenshot poll granularity ~", 5, ")");
  await page.keyboard.press("Backspace").catch(() => {});
  await page.waitForTimeout(300);
}
// screenshot the whole page
await page.screenshot({ path: "/home/lufria/RAST/tests/e2e/tmp/probe4-chrome.png" });
console.log("screenshot saved");
await api("/api/linux-apps/session/close", "POST").catch(() => {});
await page.waitForTimeout(1500);
await browser.close();
