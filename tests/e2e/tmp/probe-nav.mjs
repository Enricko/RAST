// Probe: how to focus remote Chrome's omnibox on the AFTER build (Ctrl+L is now reserved by the shell).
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
const ck = alice.cookies.map((r) => r.split(";")[0]).join("; ");
const csrf = alice.json.csrfToken;

const browser = await chromium.launch({ headless: true, executablePath: "/home/lufria/.cache/ms-playwright/chromium-1248/chrome-linux64/chrome", args: ["--no-sandbox", "--disable-gpu", "--disable-dev-shm-usage"] });
const context = await browser.newContext({ viewport: { width: 1480, height: 920 }, ignoreHTTPSErrors: true });
const u = new URL(BASE);
await context.addCookies(alice.cookies.map((raw) => { const pair = raw.split(";")[0]; const i = pair.indexOf("="); return { name: pair.slice(0, i), value: pair.slice(i + 1), domain: u.hostname, path: "/", secure: true, sameSite: "Lax" }; }));
const page = await context.newPage();
await page.goto(`${BASE}/`, { waitUntil: "domcontentloaded" });
await page.waitForSelector(".taskbar", { timeout: 30000 });
await page.waitForTimeout(1500);
// Launch Chrome (new window) if needed
let windows = await page.evaluate(() => [...document.querySelectorAll(".window[data-window-id]")].map((el) => ({ id: el.dataset.windowId, appId: el.dataset.appId })));
if (!windows.some((w) => /^linux:/.test(w.appId))) {
  await page.locator(".taskbar-start").click();
  await page.waitForSelector(".start-menu", { timeout: 10000 });
  await page.locator(".start-menu .menu-app", { hasText: "Google Chrome" }).first().click();
  for (let i = 0; i < 400; i += 1) {
    windows = await page.evaluate(() => [...document.querySelectorAll(".window[data-window-id]")].map((el) => ({ id: el.dataset.windowId, appId: el.dataset.appId })));
    if (windows.some((w) => /^linux:/.test(w.appId))) break;
    await page.waitForTimeout(100);
  }
}
await page.waitForTimeout(3000);
const wbox = await page.evaluate(() => {
  const el = [...document.querySelectorAll(".window[data-window-id]")].find((w) => /^linux:/.test(w.dataset.appId));
  const r = el.getBoundingClientRect();
  return { x: r.x, y: r.y, width: r.width, height: r.height };
});
console.log("wbox:", JSON.stringify(wbox));
await page.mouse.click(wbox.x + wbox.width / 2, wbox.y + 500);
await page.waitForTimeout(400);

async function shot(name) { await page.screenshot({ path: `/home/lufria/RAST/tests/e2e/tmp/nav-${name}.png` }); }

// Attempt 1: Alt+D
await page.keyboard.press("Alt+KeyD");
await page.waitForTimeout(400);
await page.keyboard.type("about:blank", { delay: 15 });
await page.waitForTimeout(500);
await shot("altd-typed");
await page.keyboard.press("Enter");
await page.waitForTimeout(2500);
await shot("altd-entered");
console.log("tried Alt+D");

// Attempt 2: F6
await page.keyboard.press("F6");
await page.waitForTimeout(400);
await page.keyboard.type("about:blank", { delay: 15 });
await page.waitForTimeout(400);
await shot("f6-typed");
console.log("tried F6");
await browser.close();
