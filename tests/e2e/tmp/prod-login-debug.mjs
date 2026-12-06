// Debug the production login page (git-ignored tmp dir; prints no secrets).
import { readFileSync } from "node:fs";
import { chromium } from "playwright";

const URL = "https://desktop.lufria.tech";
const credsPath = "/home/lufria/.config/rast-test/creds";
const creds = new Map();
for (const line of readFileSync(credsPath, "utf8").split("\n")) {
  const t = line.trim();
  if (!t || t.startsWith("#")) continue;
  const i = t.indexOf("=");
  if (i > 0) creds.set(t.slice(0, i).trim(), t.slice(i + 1).trim());
}
const password = creds.get("t-alice");
if (!password) throw new Error("no t-alice credentials");

const browser = await chromium.launch({
  headless: true,
  executablePath: "/home/lufria/.cache/ms-playwright/chromium-1248/chrome-linux64/chrome",
  args: ["--no-sandbox", "--disable-gpu", "--disable-dev-shm-usage"],
});
const context = await browser.newContext({ viewport: { width: 1480, height: 920 }, ignoreHTTPSErrors: true });
const page = await context.newPage();
const logs = [];
page.on("console", (m) => logs.push(`${m.type()}: ${m.text().slice(0, 300)}`));
page.on("pageerror", (e) => logs.push(`pageerror: ${String(e).slice(0, 300)}`));
page.on("response", (r) => {
  if (r.url().includes("/api/") && r.status() >= 400) logs.push(`HTTP ${r.status()} ${r.request().method()} ${r.url()}`);
});

const response = await page.goto(`${URL}/`, { waitUntil: "domcontentloaded" });
console.log("goto status:", response?.status(), "url:", page.url(), "title:", await page.title());
await page.waitForTimeout(2500);

const state = async (label) => {
  const info = await page.evaluate(() => ({
    url: location.href,
    title: document.title,
    hasAuthForm: !!document.querySelector(".auth-form"),
    hasUsername: !!document.querySelector('input[name="username"]'),
    hasPassword: !!document.querySelector('input[type="password"]'),
    hasTaskbar: !!document.querySelector(".taskbar"),
    hasBoot: !!document.querySelector(".boot-screen, .loading-screen, .splash"),
    bodyText: (document.body.innerText || "").slice(0, 600),
    buttons: [...document.querySelectorAll("button, input[type=submit]")].map((b) => (b.textContent || b.value || b.getAttribute("aria-label") || b.type || "").trim()).filter(Boolean).slice(0, 20),
  }));
  console.log(`\n--- ${label} ---`);
  console.log(JSON.stringify(info, null, 2));
  return info;
};

await state("initial");

if (await page.locator('input[name="username"]').count()) {
  await page.fill('input[name="username"]', "t-alice");
  await page.fill('input[type="password"]', password);
  const submit = page.locator('.auth-form button[type="submit"], button:has-text("Sign in")').first();
  console.log("clicking submit:", await submit.count());
  await submit.click();
  await page.waitForTimeout(5000);
  await state("after submit (immediate)");
  try {
    await page.waitForSelector(".taskbar", { timeout: 30_000 });
    console.log("taskbar appeared!");
  } catch (error) {
    console.log("taskbar still missing:", error.message.split("\n")[0]);
  }
  const me = await page.evaluate(async () => {
    const r = await fetch("/api/auth/me", { credentials: "same-origin" });
    return { status: r.status, body: r.status === 200 ? await r.json() : await r.text() };
  });
  console.log("me:", JSON.stringify(me).slice(0, 500));
  await state("final");
}

await page.screenshot({ path: "/tmp/prod-login-debug.png", fullPage: true });
console.log("\nscreenshot: /tmp/prod-login-debug.png");
console.log("\nconsole/network log:\n" + logs.slice(-30).join("\n"));
await context.close();
await browser.close();
