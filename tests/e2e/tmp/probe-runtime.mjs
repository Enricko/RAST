// Probe: production runtime DOM/shim/client introspection (temporary; gitignored).
import { readFileSync } from "node:fs";
import { chromium } from "playwright";

const BASE = process.env.RAST_PROBE_BASE || "https://desktop.lufria.tech";
const CREDS = "/home/lufria/.config/rast-test/creds";

function readCreds() {
  const values = {};
  for (const line of readFileSync(CREDS, "utf8").split("\n")) {
    const trimmed = line.trim();
    if (!trimmed || trimmed.startsWith("#")) continue;
    const index = trimmed.indexOf("=");
    if (index > 0) values[trimmed.slice(0, index).trim()] = trimmed.slice(index + 1).trim();
  }
  return values;
}

const creds = readCreds();
console.log("cred keys:", Object.keys(creds).join(","));

async function apiLogin(username, password) {
  const response = await fetch(`${BASE}/api/auth/login`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ username, password }),
  });
  const text = await response.text();
  let json = null;
  try { json = JSON.parse(text); } catch {}
  return { status: response.status, json, setCookie: response.headers.getSetCookie?.() ?? [] };
}

const admin = await apiLogin(creds["t-admin"].split(":")[0] === "t-admin" ? "t-admin" : "t-admin", creds["t-admin"]);
console.log("admin login:", admin.status, admin.json?.user ? `user=${admin.json.user.username} role=${admin.json.user.role}` : admin.json);
if (admin.status !== 200) {
  // maybe value is "user:pass"
  const [u, p] = creds["t-admin"].split(":");
  console.log("retry user:pass", u, p ? "<has-pass>" : "<none>");
  const retry = await apiLogin(u, p);
  console.log("retry:", retry.status, retry.json?.user?.username);
}

const alice = await apiLogin("t-alice", creds["t-alice"]);
console.log("alice login:", alice.status, alice.json?.user ? `id=${alice.json.user.id} username=${alice.json.user.username} role=${alice.json.user.role}` : alice.json);

// Use admin cookie to list apps.
const cookieHeader = (cookies) => cookies.map((c) => c.split(";")[0]).join("; ");
if (admin.status === 200) {
  const csrf = admin.json.csrfToken;
  const res = await fetch(`${BASE}/api/linux-apps`, { headers: { Cookie: cookieHeader(admin.setCookie), "X-CSRF-Token": csrf } });
  const listing = await res.json();
  console.log("apps:", JSON.stringify((listing.apps ?? []).map((a) => ({ id: a.id, name: a.name, status: a.status, backend: a.backend, visibility: a.visibility })), null, 1));
  console.log("session:", JSON.stringify(listing.session ?? null).slice(0, 300));
}

// Browser part: use alice cookie jar injected into context, then load desktop.
const auth = alice.status === 200 ? alice : admin;
const browser = await chromium.launch({ headless: true, executablePath: "/home/lufria/.cache/ms-playwright/chromium-1248/chrome-linux64/chrome", args: ["--no-sandbox", "--disable-gpu", "--disable-dev-shm-usage", "--disable-background-timer-throttling", "--disable-renderer-backgrounding"] });
const context = await browser.newContext({ viewport: { width: 1480, height: 920 }, ignoreHTTPSErrors: true });
const url = new URL(BASE);
await context.addCookies(auth.setCookie.map((raw) => {
  const pair = raw.split(";")[0];
  const index = pair.indexOf("=");
  return { name: pair.slice(0, index), value: pair.slice(index + 1), domain: url.hostname, path: "/", secure: true, sameSite: "Lax", expires: Math.floor(Date.now() / 1000) + 3600 };
}));
const page = await context.newPage();
page.setDefaultTimeout(30000);
page.on("console", (m) => console.log("console:", m.type(), m.text().slice(0, 300)));
page.on("pageerror", (e) => console.log("pageerror:", String(e).slice(0, 300)));
await page.goto(`${BASE}/`, { waitUntil: "domcontentloaded" });
await page.waitForSelector(".taskbar", { timeout: 30000 });
console.log("desktop loaded; title:", await page.title());

// Inspect top-level DOM structure.
const summary = await page.evaluate(() => {
  const windows = [...document.querySelectorAll(".window[data-window-id]")].map((el) => ({
    id: el.dataset.windowId, appId: el.dataset.appId, title: el.querySelector(".win-title")?.textContent?.trim(),
    bodyChildren: el.querySelector(".win-body") ? [...el.querySelector(".win-body").children].map((c) => c.tagName + "." + c.className) : null,
  }));
  const iframes = [...document.querySelectorAll("iframe")].map((f) => ({ className: f.className, src: f.src }));
  return { windows, iframes, taskbar: document.querySelectorAll(".taskbar-app").length };
});
console.log("dom:", JSON.stringify(summary, null, 1));

// Start menu contents.
await page.locator(".taskbar-start").click().catch(async () => { await page.locator(".taskbar-start-button, [data-action=start]").first().click(); });
await page.waitForTimeout(800);
const menu = await page.evaluate(() => ({
  menuFound: Boolean(document.querySelector(".start-menu")),
  apps: [...document.querySelectorAll(".start-menu .menu-app")].map((el) => el.textContent.trim().slice(0, 80)),
}));
console.log("menu:", JSON.stringify(menu, null, 1));
await page.keyboard.press("Escape").catch(() => {});

// Open App Center if present to see what's installed? Instead try launching Chrome.
const chromeVisible = menu.apps.some((t) => /chrome/i.test(t));
console.log("chrome visible in menu:", chromeVisible);
if (chromeVisible) {
  const t0 = Date.now();
  await page.locator(".taskbar-start").click().catch(() => {});
  await page.waitForTimeout(500);
  const search = page.locator(".start-menu .menu-search");
  if (await search.count()) await search.fill("chrome");
  const tile = page.locator(".start-menu .menu-app", { hasText: /chrome/i }).first();
  await tile.click();
  let win = null;
  while (Date.now() - t0 < 120000) {
    const w = await page.evaluate(() => [...document.querySelectorAll(".window[data-window-id]")].map((el) => ({ id: el.dataset.windowId, appId: el.dataset.appId, title: el.querySelector(".win-title")?.textContent?.trim() })));
    if (w.length) { win = w; break; }
    await page.waitForTimeout(250);
  }
  console.log("launch → windows:", Date.now() - t0, "ms", JSON.stringify(win));
  // wait for the native session frame + shim
  await page.waitForTimeout(6000);
  const inspect = await page.evaluate(() => {
    const frameEl = document.querySelector("iframe.linux-native-session-frame");
    const out = { frame: frameEl ? frameEl.src : null };
    try {
      const RN = frameEl && frameEl.contentWindow.RASTNative;
      out.shimVersion = RN?.version ?? null;
      out.shimReady = RN?.ready ?? null;
      out.shimWindows = RN?.windows?.() ?? null;
      const client = RN?.client;
      out.clientKeys = client ? Object.keys(client).slice(0, 120) : null;
      out.client = client ? {
        connected: client.connected, encoding: client.encoding, quality: client.quality, speed: client.speed,
        batch_delay: client.batch_delay, batch_max_delay: client.batch_max_delay,
        client_ping_latency: client.client_ping_latency, server_ping_latency: client.server_ping_latency,
        server_load: client.server_load, server_last_info: client.server_last_info,
        server_version: client.server_version,
      } : null;
    } catch (e) { out.error = String(e); }
    // windows and their canvases (adopted into RAST window bodies)
    out.rastWindows = [...document.querySelectorAll(".window[data-window-id]")].map((el) => {
      const canvases = [...el.querySelectorAll("canvas")].map((c) => ({ w: c.width, h: c.height, cls: c.className }));
      return { id: el.dataset.windowId, appId: el.dataset.appId, title: el.querySelector(".win-title")?.textContent?.trim(), canvases };
    });
    return out;
  });
  console.log("native:", JSON.stringify(inspect, null, 1));
}
await page.screenshot({ path: "/home/lufria/RAST/tests/e2e/tmp/probe-desktop.png" }).catch(() => {});
await browser.close();
