// Quick probe: does the fixture POPUP button create a mirrored second RAST window?
import { readFileSync } from "node:fs";
import { execFileSync } from "node:child_process";
import { createServer } from "node:http";
import { chromium } from "playwright";

const BASE = "https://desktop.lufria.tech";
const values = {};
for (const line of readFileSync("/home/lufria/.config/rast-test/creds", "utf8").split("\n")) {
  const t = line.trim(); if (!t || t.startsWith("#")) continue;
  const i = t.indexOf("="); if (i > 0) values[t.slice(0, i).trim()] = t.slice(i + 1).trim();
}
const login = async (u, p) => { const r = await fetch(`${BASE}/api/auth/login`, { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ username: u, password: p }) }); return { json: await r.json(), cookies: r.headers.getSetCookie?.() ?? [] }; };
const alice = await login("t-alice", values["t-alice"]);
const ck = alice.cookies.map((r) => r.split(";")[0]).join("; ");
const api = (p, m = "GET") => fetch(`${BASE}${p}`, { method: m, headers: { Cookie: ck, "X-CSRF-Token": alice.json.csrfToken } });

const html = readFileSync("/home/lufria/RAST/tests/e2e/perf/bench-page.html");
const server = createServer((req, res) => { res.writeHead(200, { "Content-Type": "text/html" }); res.end(html); });
await new Promise((r) => server.listen(8796, "127.0.0.1", r));

const browser = await chromium.launch({ headless: true, executablePath: "/home/lufria/.cache/ms-playwright/chromium-1248/chrome-linux64/chrome", args: ["--no-sandbox", "--disable-gpu", "--disable-dev-shm-usage"] });
const context = await browser.newContext({ viewport: { width: 1480, height: 920 }, ignoreHTTPSErrors: true });
const u = new URL(BASE);
await context.addCookies(alice.cookies.map((raw) => { const pair = raw.split(";")[0]; const i = pair.indexOf("="); return { name: pair.slice(0, i), value: pair.slice(i + 1), domain: u.hostname, path: "/", secure: true, sameSite: "Lax" }; }));
const page = await context.newPage();
await page.goto(`${BASE}/`, { waitUntil: "domcontentloaded" });
await page.waitForSelector(".taskbar", { timeout: 30000 });
await page.waitForTimeout(1500);
await page.locator(".taskbar-start").click();
await page.waitForSelector(".start-menu", { timeout: 10000 });
await page.locator(".start-menu .menu-app", { hasText: "Google Chrome" }).first().click();
for (let i = 0; i < 600; i += 1) {
  const ok = await page.evaluate(() => [...document.querySelectorAll(".window[data-window-id]")].some((el) => /^linux:/.test(el.dataset.appId)));
  if (ok) break;
  await page.waitForTimeout(100);
}
await page.waitForTimeout(3000);
// resize + focus
await page.evaluate(() => {
  const RN = document.querySelector("iframe.linux-native-session-frame")?.contentWindow?.RASTNative;
  const w = RN.windows()[0];
  RN.resizeWindow(w.wid, { width: 1440, height: 860 });
});
await page.waitForTimeout(1500);
const box = await page.evaluate(() => { const el = [...document.querySelectorAll(".window[data-window-id]")].find((w) => /^linux:/.test(w.dataset.appId)); const r = el.getBoundingClientRect(); return { x: r.x, y: r.y, width: r.width, height: r.height }; });
await page.mouse.click(box.x + box.width / 2, box.y + box.height - 60);
await page.waitForTimeout(300);
await page.keyboard.press("Alt+KeyD");
await page.waitForTimeout(300);
await page.keyboard.type("http://127.0.0.1:8796/?mode=type", { delay: 8 });
await page.keyboard.press("Enter");
await page.waitForTimeout(7000);
await page.screenshot({ path: "/home/lufria/RAST/tests/e2e/tmp/popup-before.png" });
const before = await page.evaluate(() => ({
  shell: [...document.querySelectorAll(".window[data-window-id]")].map((el) => el.dataset.appId),
  shim: document.querySelector("iframe.linux-native-session-frame")?.contentWindow?.RASTNative?.windows?.().map((w) => ({ wid: w.wid, title: w.title, type: w.windowType })),
}));
console.log("before:", JSON.stringify(before));
// click the popup button (content origin from box: y+123, x+1, height box.height-124)
const content = { x: box.x + 1, y: box.y + 123, width: box.width - 2, height: box.height - 124 };
// Focus the page in the centre (pointer mapping works there), then press "p":
// the page opens a real second Chrome window from a trusted key gesture.
await page.mouse.click(content.x + content.width / 2, content.y + content.height / 2);
await page.waitForTimeout(400);
await page.keyboard.press("KeyP");
await page.waitForTimeout(6000);
await page.screenshot({ path: "/home/lufria/RAST/tests/e2e/tmp/popup-after.png" });
const after = await page.evaluate(() => ({
  shell: [...document.querySelectorAll(".window[data-window-id]")].map((el) => el.dataset.appId),
  shim: document.querySelector("iframe.linux-native-session-frame")?.contentWindow?.RASTNative?.windows?.().map((w) => ({ wid: w.wid, title: w.title, type: w.windowType })),
}));
console.log("after:", JSON.stringify(after));
try {
  const session = await api("/api/linux-apps/session").then((r) => r.json());
  const display = session?.session?.display;
  const uid = (execFileSync("getent", ["passwd"], { encoding: "utf8" }).split("\n").find((l) => l.startsWith("rast-u127:")) ?? "").split(":")[2];
  const info = execFileSync("sudo", ["-n", "-u", "rast-u127", "env", `XDG_RUNTIME_DIR=/run/rast-linux/${uid}`, "xpra", "info", `--socket-dir=/run/rast-linux/${uid}/sockets`, `:${display}`], { encoding: "utf8", timeout: 30000, maxBuffer: 64 * 1024 * 1024 });
  console.log("xpra windows:", JSON.stringify(info.split("\n").filter((l) => /client\.0\.window\.[0-9]+\.(title|width|height|window-type)/.test(l)).slice(0, 20)));
} catch (e) { console.log("xpra info err:", String(e).slice(0, 200)); }
await api("/api/linux-apps/session/close", "POST").catch(() => {});
await browser.close();
server.close();
