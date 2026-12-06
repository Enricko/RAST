// Probe 2: alice permissions + desktop selectors.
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

async function login(user, pass) {
  const r = await fetch(`${BASE}/api/auth/login`, { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ username: user, password: pass }) });
  return { status: r.status, json: await r.json().catch(() => null), cookies: r.headers.getSetCookie?.() ?? [] };
}
const alice = await login("t-alice", values["t-alice"]);
const cookies = alice.cookies.map((raw) => raw.split(";")[0]).join("; ");
const csrf = alice.json.csrfToken;
for (const path of ["/api/auth/me", "/api/linux-apps", "/api/linux-apps/session", "/api/apps", "/api/desktop/apps", "/api/settings"]) {
  const r = await fetch(`${BASE}${path}`, { headers: { Cookie: cookies, "X-CSRF-Token": csrf } });
  const text = await r.text();
  console.log(path, r.status, text.slice(0, 260).replace(/\n/g, " "));
}

const browser = await chromium.launch({ headless: true, executablePath: "/home/lufria/.cache/ms-playwright/chromium-1248/chrome-linux64/chrome", args: ["--no-sandbox", "--disable-gpu", "--disable-dev-shm-usage"] });
const context = await browser.newContext({ viewport: { width: 1480, height: 920 }, ignoreHTTPSErrors: true });
const u = new URL(BASE);
await context.addCookies(alice.cookies.map((raw) => {
  const pair = raw.split(";")[0]; const i = pair.indexOf("=");
  return { name: pair.slice(0, i), value: pair.slice(i + 1), domain: u.hostname, path: "/", secure: true, sameSite: "Lax" };
}));
const page = await context.newPage();
page.setDefaultTimeout(30000);
page.on("requestfailed", (r) => console.log("requestfailed:", r.url(), r.failure()?.errorText));
page.on("response", (r) => { if (r.status() >= 400) console.log("http>=400:", r.status(), r.url()); });
await page.goto(`${BASE}/`, { waitUntil: "domcontentloaded" });
await page.waitForSelector(".taskbar", { timeout: 30000 });
await page.waitForTimeout(3000);
const dom = await page.evaluate(() => ({
  title: document.title,
  taskbarHtml: document.querySelector(".taskbar")?.outerHTML?.slice(0, 2500),
  startLike: [...document.querySelectorAll("[class*=start]")].map((el) => el.tagName + "." + el.className).slice(0, 20),
  bodyClasses: document.body.className,
  appLaunchers: [...document.querySelectorAll("[data-app-id], .menu-app, .desktop-icon")].map((el) => (el.dataset.appId ?? el.className) + "|" + el.textContent.trim().slice(0, 40)),
  bootScreen: Boolean(document.querySelector(".boot-screen, .loading-screen, .splash")),
  appCenter: [...document.querySelectorAll(".window")].length,
}));
console.log(JSON.stringify(dom, null, 1));
// try clicking every plausible start button and report whether a menu appears
for (const sel of [".taskbar-start", ".taskbar-start-button", ".start-button", ".taskbar button", ".taskbar > *"]) {
  const loc = page.locator(sel).first();
  if (!(await loc.count())) { console.log("missing:", sel); continue; }
  await loc.click({ timeout: 3000 }).catch((e) => console.log("click fail", sel, String(e).slice(0, 120)));
  await page.waitForTimeout(700);
  const state = await page.evaluate(() => ({
    menu: Boolean(document.querySelector(".start-menu")),
    menuItems: [...document.querySelectorAll(".menu-app")].map((el) => el.textContent.trim().slice(0, 50)).slice(0, 25),
    overlays: [...document.querySelectorAll("[class*=menu], [class*=launcher], [class*=start]")].map((el) => el.tagName + "." + el.className).slice(0, 15),
  }));
  console.log(sel, "→", JSON.stringify(state));
  if (state.menu) break;
}
await browser.close();
