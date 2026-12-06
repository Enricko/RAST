// Debug probe: AFTER build — launch, resize, navigate to bench page; dump what's on screen.
import { readFileSync } from "node:fs";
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
const csrf = alice.json.csrfToken;
const ck = alice.cookies.map((r) => r.split(";")[0]).join("; ");
const api = (p, m = "GET") => fetch(`${BASE}${p}`, { method: m, headers: { Cookie: ck, "X-CSRF-Token": csrf } });
const state0 = await api("/api/linux-apps/session").then((r) => r.json());
console.log("session before:", JSON.stringify(state0.session ? { display: state0.session.display, apps: state0.session.apps?.map((a) => a.appId), status: state0.session.status } : null));
// Keep the existing session if present; otherwise the launch creates it.

const browser = await chromium.launch({ headless: true, executablePath: "/home/lufria/.cache/ms-playwright/chromium-1248/chrome-linux64/chrome", args: ["--no-sandbox", "--disable-gpu", "--disable-dev-shm-usage"] });
const context = await browser.newContext({ viewport: { width: 1480, height: 920 }, ignoreHTTPSErrors: true });
const u = new URL(BASE);
await context.addCookies(alice.cookies.map((raw) => { const pair = raw.split(";")[0]; const i = pair.indexOf("="); return { name: pair.slice(0, i), value: pair.slice(i + 1), domain: u.hostname, path: "/", secure: true, sameSite: "Lax" }; }));
const page = await context.newPage();
page.setDefaultTimeout(30000);
const logs = [];
page.on("console", (m) => { if (m.type() !== "log") logs.push(`${m.type()}: ${m.text().slice(0, 200)}`); });
page.on("pageerror", (e) => logs.push("pageerror: " + String(e).slice(0, 200)));
await page.goto(`${BASE}/`, { waitUntil: "domcontentloaded" });
await page.waitForSelector(".taskbar", { timeout: 30000 });
await page.waitForTimeout(1500);

// launch Chrome if there is no adopted window yet
let windows = await page.evaluate(() => [...document.querySelectorAll(".window[data-window-id]")].map((el) => ({ id: el.dataset.windowId, appId: el.dataset.appId, title: el.querySelector(".win-title")?.textContent?.trim() })));
console.log("initial windows:", JSON.stringify(windows));
if (!windows.some((w) => /^linux:/.test(w.appId))) {
  await page.locator(".taskbar-start").click();
  await page.waitForSelector(".start-menu", { timeout: 10000 });
  await page.locator(".start-menu .menu-app", { hasText: "Google Chrome" }).first().click();
  for (let i = 0; i < 400; i += 1) {
    windows = await page.evaluate(() => [...document.querySelectorAll(".window[data-window-id]")].map((el) => ({ id: el.dataset.windowId, appId: el.dataset.appId, title: el.querySelector(".win-title")?.textContent?.trim() })));
    if (windows.some((w) => /^linux:/.test(w.appId))) break;
    await page.waitForTimeout(100);
  }
}
console.log("windows after launch:", JSON.stringify(windows));
await page.waitForTimeout(4000);
const shim = await page.evaluate(() => {
  const frame = document.querySelector("iframe.linux-native-session-frame");
  const RN = frame?.contentWindow?.RASTNative ?? null;
  return { frameSrc: frame?.src ?? null, ready: RN?.ready, connected: RN?.client?.connected, windows: RN?.windows?.() ?? null };
});
console.log("shim:", JSON.stringify(shim));
const wbox = await page.evaluate(() => {
  const el = [...document.querySelectorAll(".window[data-window-id]")].find((w) => /^linux:/.test(w.dataset.appId));
  const r = el.getBoundingClientRect();
  return { id: el.dataset.windowId, x: r.x, y: r.y, width: r.width, height: r.height };
});
console.log("wbox:", JSON.stringify(wbox));
const resized = await page.evaluate(() => {
  const RN = document.querySelector("iframe.linux-native-session-frame").contentWindow.RASTNative;
  const w = RN.windows()[0];
  return { ok: RN.resizeWindow(w.wid, { width: 1440, height: 860 }), wid: w.wid };
});
console.log("resize:", JSON.stringify(resized));
await page.waitForTimeout(2000);
await page.screenshot({ path: "/home/lufria/RAST/tests/e2e/tmp/after-debug-before-nav.png" });

// Try navigation
await page.mouse.click(wbox.x + wbox.width / 2, wbox.y + 500);
await page.waitForTimeout(500);
await page.keyboard.press("Control+KeyL");
await page.waitForTimeout(500);
await page.screenshot({ path: "/home/lufria/RAST/tests/e2e/tmp/after-debug-ctrl-l.png" });
await page.keyboard.type("http://127.0.0.1:8799/?mode=type", { delay: 10 });
await page.waitForTimeout(500);
await page.screenshot({ path: "/home/lufria/RAST/tests/e2e/tmp/after-debug-typed.png" });
await page.keyboard.press("Enter");
await page.waitForTimeout(6000);
await page.screenshot({ path: "/home/lufria/RAST/tests/e2e/tmp/after-debug-after-nav.png" });
const dom = await page.evaluate(() => {
  const el = [...document.querySelectorAll(".window[data-window-id]")].find((w) => /^linux:/.test(w.dataset.appId));
  const body = el?.querySelector(".win-body");
  return {
    windowClass: el?.className,
    bodyChildren: [...(body?.children ?? [])].map((c) => c.tagName + "." + String(c.className).slice(0, 80)),
    iframes: body?.querySelectorAll("iframe").length,
    canvases: body?.querySelectorAll("canvas").length,
    adoptedNodes: body?.querySelectorAll(".rast-native-xpra-window").length,
    canvasSizes: [...(body?.querySelectorAll("canvas") ?? [])].map((c) => `${c.width}x${c.height}`),
  };
});
console.log("dom:", JSON.stringify(dom));
console.log("logs:", JSON.stringify(logs.slice(0, 12)));
const session = await api("/api/linux-apps/session").then((r) => r.json());
console.log("session:", JSON.stringify({ display: session.session?.display, status: session.session?.status, apps: session.session?.apps?.map((a) => ({ appId: a.appId, status: a.status })) }));
await browser.close();
