// Probe 3: launch Chrome as t-alice on production, inspect native window/shim/client/xpra info.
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
console.log("alice id:", alice.json.user.id);

// close any existing session first
await fetch(`${BASE}/api/linux-apps/session/close`, { method: "POST", headers: { Cookie: cookieStr, "X-CSRF-Token": csrf } }).catch(() => {});
await new Promise((r) => setTimeout(r, 3000));

const browser = await chromium.launch({ headless: true, executablePath: "/home/lufria/.cache/ms-playwright/chromium-1248/chrome-linux64/chrome", args: ["--no-sandbox", "--disable-gpu", "--disable-dev-shm-usage", "--disable-background-timer-throttling", "--disable-renderer-backgrounding"] });
const context = await browser.newContext({ viewport: { width: 1480, height: 920 }, ignoreHTTPSErrors: true });
const u = new URL(BASE);
await context.addCookies(alice.cookies.map((raw) => { const pair = raw.split(";")[0]; const i = pair.indexOf("="); return { name: pair.slice(0, i), value: pair.slice(i + 1), domain: u.hostname, path: "/", secure: true, sameSite: "Lax" }; }));
const page = await context.newPage();
page.setDefaultTimeout(30000);
const logs = [];
page.on("console", (m) => { if (m.type() === "error" || m.type() === "warning") logs.push(m.type() + ": " + m.text().slice(0, 200)); });
await page.goto(`${BASE}/`, { waitUntil: "domcontentloaded" });
await page.waitForSelector(".taskbar", { timeout: 30000 });
await page.waitForTimeout(2500);

const t0 = Date.now();
await page.locator(".taskbar-start").click();
await page.waitForSelector(".start-menu", { timeout: 10000 });
const tile = page.locator(".start-menu .menu-app", { hasText: "Google Chrome" }).first();
await tile.click();
let windows = [];
while (Date.now() - t0 < 180000) {
  windows = await page.evaluate(() => [...document.querySelectorAll(".window[data-window-id]")].map((el) => ({ id: el.dataset.windowId, appId: el.dataset.appId, title: el.querySelector(".win-title")?.textContent?.trim(), rect: el.getBoundingClientRect().toJSON() })));
  if (windows.length) break;
  await page.waitForTimeout(150);
}
console.log("launch→window ms:", Date.now() - t0, JSON.stringify(windows));
await page.waitForTimeout(4000);

const inspect = await page.evaluate(() => {
  const frameEl = document.querySelector("iframe.linux-native-session-frame");
  const out = { frameSrc: frameEl?.src ?? null };
  let RN = null;
  try { RN = frameEl?.contentWindow?.RASTNative ?? null; } catch (e) { out.shimErr = String(e); }
  out.shim = RN ? { version: RN.version, ready: RN.ready, state: RN.snapshot?.() } : null;
  const client = RN?.client ?? null;
  if (client) {
    out.client = {
      connected: client.connected,
      keys: Object.keys(client).filter((k) => /encod|qual|speed|batch|latency|load|info|packet|frame|bandwidth|bitrate/i.test(k)),
      encoding: client.encoding, quality: client.quality, speed: client.speed,
      batch_delay: client.batch_delay, batch_max_delay: client.batch_max_delay,
      client_ping_latency: client.client_ping_latency, server_ping_latency: client.server_ping_latency,
      server_load: client.server_load,
      server_last_info: client.server_last_info ?? null,
      server_version: client.server_version,
      server_platform: client.server_platform,
      session_name: client.session_name,
    };
  }
  out.rastWindows = [...document.querySelectorAll(".window[data-window-id]")].map((el) => ({
    id: el.dataset.windowId, appId: el.dataset.appId, title: el.querySelector(".win-title")?.textContent?.trim(),
    marks: el.className,
    canvases: [...el.querySelectorAll("canvas")].map((c) => ({ w: c.width, h: c.height, cls: c.className, ctx2d: Boolean(c.getContext("2d")) })),
    childTags: [...(el.querySelector(".win-body")?.children ?? [])].map((c) => c.tagName + "." + c.className).slice(0, 10),
  }));
  return out;
});
console.log("inspect:", JSON.stringify(inspect, null, 1).slice(0, 12000));
console.log("page logs:", logs.slice(0, 10));

// xpra session facts from the host
try {
  const show = execFileSync("sudo", ["-n", "systemctl", "show", "rast-xpra-u127", "-p", "MainPID", "-p", "ExecStart", "-p", "ActiveState"], { encoding: "utf8" });
  console.log("systemctl:\n" + show.slice(0, 1500));
} catch (e) { console.log("systemctl err:", String(e).slice(0, 300)); }
const session = await fetch(`${BASE}/api/linux-apps/session`, { headers: { Cookie: cookieStr, "X-CSRF-Token": csrf } }).then((r) => r.json());
console.log("session:", JSON.stringify(session).slice(0, 1200));
const display = session?.session?.display;
if (display) {
  for (const [label, cmd] of [
    ["xpra info", ["-n", "-u", "rast-u200127", "env", "XDG_RUNTIME_DIR=/run/rast-linux/200127", "xpra", "info", `--socket-dir=/run/rast-linux/200127/sockets`, `:${display}`]],
  ]) {
    try {
      const out = execFileSync("sudo", cmd, { encoding: "utf8", timeout: 20000 });
      console.log(`--- ${label} (${out.length} bytes) ---`);
      const lines = out.split("\n");
      const keys = lines.filter((l) => /encod|qual|speed|batch|bandwidth|bitrate|latency|frame|codec|scal|region|pixel|dpi|state|version|display|screen|client\.|session\./i.test(l)).slice(0, 120);
      console.log(keys.join("\n"));
      if (!keys.length) console.log(out.slice(0, 4000));
    } catch (e) { console.log(label, "err:", String(e).slice(0, 500)); }
  }
  try {
    const out = execFileSync("sudo", ["-n", "tail", "-n", "400", "/run/rast-linux/200127/xpra.log"], { encoding: "utf8", timeout: 10000 });
    const lines = out.split("\n").filter((l) => /encod|codec|scal|batch|quality|speed|pixel|region/i.test(l)).slice(-30);
    console.log("--- xpra.log encoding lines ---\n" + lines.join("\n"));
  } catch (e) { console.log("log err:", String(e).slice(0, 300)); }
}
console.log("wall:", Date.now() - t0, "ms");
await page.screenshot({ path: "/home/lufria/RAST/tests/e2e/tmp/probe3-chrome.png" }).catch(() => {});
// close the test-user session to leave production clean
await fetch(`${BASE}/api/linux-apps/session/close`, { method: "POST", headers: { Cookie: cookieStr, "X-CSRF-Token": csrf } }).catch(() => {});
await page.waitForTimeout(1500);
console.log("session closed");
await browser.close();
