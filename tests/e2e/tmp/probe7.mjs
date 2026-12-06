// Probe 7: navigation via in-page buttons, scroll detection, anim/video fps, websocket bytes.
import { readFileSync, writeFileSync } from "node:fs";
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { createServer } from "node:http";
import { inflateSync } from "node:zlib";
import { chromium } from "playwright";

// --- minimal PNG decoder (8-bit RGB/RGBA, non-interlaced; Playwright output) ---
function decodePng(buffer) {
  if (buffer.readUInt32BE(0) !== 0x89504e47) throw new Error("not png");
  let offset = 8;
  let width = 0; let height = 0; let colorType = 0; let bitDepth = 0;
  const idat = [];
  while (offset < buffer.length) {
    const length = buffer.readUInt32BE(offset);
    const type = buffer.toString("ascii", offset + 4, offset + 8);
    const data = buffer.subarray(offset + 8, offset + 8 + length);
    if (type === "IHDR") {
      width = data.readUInt32BE(0); height = data.readUInt32BE(4);
      bitDepth = data[8]; colorType = data[9];
      if (data[12] !== 0) throw new Error("interlaced png");
    } else if (type === "IDAT") idat.push(data);
    else if (type === "IEND") break;
    offset += 12 + length;
  }
  if (bitDepth !== 8) throw new Error(`bit depth ${bitDepth}`);
  const channels = colorType === 6 ? 4 : colorType === 2 ? 3 : colorType === 0 ? 1 : -1;
  if (channels < 0) throw new Error(`color type ${colorType}`);
  const raw = inflateSync(Buffer.concat(idat));
  const stride = width * channels;
  const pixels = Buffer.alloc(height * stride);
  let previous = Buffer.alloc(stride);
  for (let y = 0; y < height; y += 1) {
    const filter = raw[y * (stride + 1)];
    const line = raw.subarray(y * (stride + 1) + 1, (y + 1) * (stride + 1));
    const out = pixels.subarray(y * stride, (y + 1) * stride);
    for (let x = 0; x < stride; x += 1) {
      const left = x >= channels ? out[x - channels] : 0;
      const up = previous[x];
      const upLeft = x >= channels ? previous[x - channels] : 0;
      let value = line[x];
      switch (filter) {
        case 0: break;
        case 1: value = (value + left) & 0xff; break;
        case 2: value = (value + up) & 0xff; break;
        case 3: value = (value + ((left + up) >> 1)) & 0xff; break;
        case 4: {
          const p = left + up - upLeft;
          const pa = Math.abs(p - left); const pb = Math.abs(p - up); const pc = Math.abs(p - upLeft);
          const pred = pa <= pb && pa <= pc ? left : pb <= pc ? up : upLeft;
          value = (value + pred) & 0xff; break;
        }
        default: throw new Error(`filter ${filter}`);
      }
      out[x] = value;
    }
    previous = out;
  }
  return { width, height, channels, pixels };
}

// --- fixture video ---
const WEBM = "/home/lufria/RAST/tests/e2e/tmp/fixture.webm";
try {
  execFileSync("/usr/bin/ffmpeg", ["-y", "-f", "lavfi", "-i", "testsrc2=size=960x540:rate=30", "-t", "6", "-c:v", "libvpx", "-b:v", "1200k", "-an", WEBM], { stdio: "ignore", timeout: 120000 });
  console.log("fixture webm:", readFileSync(WEBM).length, "bytes");
} catch (e) { console.log("ffmpeg failed:", String(e).slice(0, 200)); }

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
const server = createServer((req, res) => {
  if (req.url.startsWith("/fixture.webm")) {
    const data = readFileSync(WEBM);
    res.writeHead(200, { "Content-Type": "video/webm", "Content-Length": data.length });
    res.end(data); return;
  }
  res.writeHead(200, { "Content-Type": "text/html" }); res.end(html);
});
await new Promise((r) => server.listen(8799, "127.0.0.1", r));

const browser = await chromium.launch({ headless: true, executablePath: "/home/lufria/.cache/ms-playwright/chromium-1248/chrome-linux64/chrome", args: ["--no-sandbox", "--disable-gpu", "--disable-dev-shm-usage", "--disable-background-timer-throttling", "--disable-renderer-backgrounding"] });
const context = await browser.newContext({ viewport: { width: 1480, height: 920 }, ignoreHTTPSErrors: true });
const u = new URL(BASE);
await context.addCookies(alice.cookies.map((raw) => { const pair = raw.split(";")[0]; const i = pair.indexOf("="); return { name: pair.slice(0, i), value: pair.slice(i + 1), domain: u.hostname, path: "/", secure: true, sameSite: "Lax" }; }));
const page = await context.newPage();
let wsFrames = 0; let wsBytes = 0;
page.on("websocket", (ws) => {
  wsFrames += 1;
  ws.on("framereceived", (f) => { wsBytes += (typeof f.payload === "string" ? f.payload.length : f.payload?.length ?? 0); });
});
await page.goto(`${BASE}/`, { waitUntil: "domcontentloaded" });
await page.waitForSelector(".taskbar", { timeout: 30000 });
await page.waitForTimeout(2000);

const cdp = await context.newCDPSession(page);
const castFrames = [];
cdp.on("Page.screencastFrame", (f) => { castFrames.push({ ts: f.metadata.timestamp, data: f.data }); cdp.send("Page.screencastFrameAck", { sessionId: f.sessionId }).catch(() => {}); });
await cdp.send("Page.startScreencast", { format: "jpeg", quality: 50, maxWidth: 1000, maxHeight: 620, everyNthFrame: 1 }).catch((e) => console.log("cast err", String(e)));

const t0 = Date.now();
await page.locator(".taskbar-start").click();
await page.waitForSelector(".start-menu", { timeout: 10000 });
await page.locator(".start-menu .menu-app", { hasText: "Google Chrome" }).first().click();
while (Date.now() - t0 < 180000) {
  const ok = await page.evaluate(() => Boolean(document.querySelector("iframe.linux-native-session-frame")?.contentWindow?.RASTNative?.ready && [...document.querySelectorAll(".window[data-window-id]")].some((el) => /^linux:/.test(el.dataset.appId))));
  if (ok) break;
  await page.waitForTimeout(150);
}
console.log("launch ms:", Date.now() - t0);
await page.waitForTimeout(1500);
await page.evaluate(() => {
  const RN = document.querySelector("iframe.linux-native-session-frame").contentWindow.RASTNative;
  const w = RN.windows()[0];
  RN.resizeWindow(w.wid, { width: 1440, height: 860 });
});
await page.waitForTimeout(2000);

const wbox = async () => page.evaluate(() => { const el = [...document.querySelectorAll(".window[data-window-id]")].find((w) => /^linux:/.test(w.dataset.appId)); const r = el.getBoundingClientRect(); return { x: r.x, y: r.y, w: r.width, h: r.height }; });
let box = await wbox();
console.log("wbox:", box);
await page.mouse.click(box.x + box.w / 2, box.y + box.h / 2);
await page.waitForTimeout(400);
await page.keyboard.press("Control+KeyL");
await page.waitForTimeout(300);
await page.keyboard.type("http://127.0.0.1:8799/?mode=type", { delay: 10 });
await page.keyboard.press("Enter");
await page.waitForTimeout(6000);
await page.screenshot({ path: "/home/lufria/RAST/tests/e2e/tmp/probe7-loaded.png" });

// find the remote page content rect inside the window screenshot
const winShot = decodePng(await page.screenshot({ clip: { x: box.x, y: box.y, width: box.w, height: box.h } }));
function findContentRect(img) {
  const { width, height, channels, pixels } = img;
  const isContent = (x, y) => {
    const i = (y * width + x) * channels;
    const r = pixels[i]; const g = pixels[i + 1]; const b = pixels[i + 2];
    return Math.max(r, g, b) < 140; // page is dark; Chrome UI is light
  };
  let top = -1;
  for (let y = 0; y < height; y += 1) {
    let count = 0;
    for (let x = 0; x < width; x += 4) if (isContent(x, y)) count += 1;
    if (count > (width / 4) * 0.6) { top = y; break; }
  }
  let bottom = height - 1;
  for (let y = height - 1; y >= 0; y -= 1) {
    let count = 0;
    for (let x = 0; x < width; x += 4) if (isContent(x, y)) count += 1;
    if (count > (width / 4) * 0.6) { bottom = y; break; }
  }
  let left = -1;
  for (let x = 0; x < width; x += 1) {
    let count = 0;
    for (let y = top; y < bottom; y += 4) if (isContent(x, y)) count += 1;
    if (count > ((bottom - top) / 4) * 0.5) { left = x; break; }
  }
  let right = width - 1;
  for (let x = width - 1; x >= 0; x -= 1) {
    let count = 0;
    for (let y = top; y < bottom; y += 4) if (isContent(x, y)) count += 1;
    if (count > ((bottom - top) / 4) * 0.5) { right = x; break; }
  }
  return { top, bottom, left, right };
}
const rect = findContentRect(winShot);
console.log("content rect within window:", rect, "→ screen:", { x: box.x + rect.left, y: box.y + rect.top, w: rect.right - rect.left, h: rect.bottom - rect.top });
const content = { x: box.x + rect.left, y: box.y + rect.top, w: rect.right - rect.left, h: rect.bottom - rect.top };
const navY = content.y + 30;
const navX = (fraction) => content.x + content.w * fraction;

// typing check on type page
const typeChanged = async () => {
  const before = await page.screenshot({ clip: { x: content.x + 40, y: content.y + 140, width: 300, height: 180 } });
  await page.keyboard.press("KeyB");
  let changed = false;
  for (let i = 0; i < 50; i += 1) {
    const after = await page.screenshot({ clip: { x: content.x + 40, y: content.y + 140, width: 300, height: 180 } });
    if (!after.equals(before)) { changed = true; break; }
  }
  return changed;
};
console.log("typing works:", await typeChanged(), await typeChanged());

// navigate to scroll mode via in-page button
await page.mouse.click(navX(0.375), navY);
await page.waitForTimeout(5000);
await page.screenshot({ path: "/home/lufria/RAST/tests/e2e/tmp/probe7-scroll.png" });
const castStart = castFrames.length;
const samples = [];
for (let i = 0; i < 30; i += 1) {
  await page.mouse.wheel(0, 280);
  samples.push((await page.screenshot({ clip: { x: content.x + 100, y: content.y + 200, width: 500, height: 400 } })).toString("base64").slice(0, 0) || "");
  await new Promise((r) => setTimeout(r, 50));
}
await page.waitForTimeout(700);
const scrollFrames = castFrames.slice(castStart);
const hashes = new Set(scrollFrames.map((f) => createHash("md5").update(f.data).digest("hex")));
const deltas = [];
for (let i = 1; i < scrollFrames.length; i += 1) deltas.push(Math.round((scrollFrames[i].ts - scrollFrames[i - 1].ts) * 1000));
console.log("scroll screencast:", JSON.stringify({ frames: scrollFrames.length, distinct: hashes.size, deltas: deltas.slice(0, 40) }));

// scroll proof via screenshots distinct
const scrollShots = [];
for (let i = 0; i < 25; i += 1) {
  const clip = { x: content.x + 100, y: content.y + 200, width: 400, height: 300 };
  const shot = await page.screenshot({ clip });
  scrollShots.push(createHash("md5").update(shot).digest("hex"));
  await page.mouse.wheel(0, 200);
  await new Promise((r) => setTimeout(r, 45));
}
console.log("scroll screenshot-distinct:", new Set(scrollShots).size, "/", scrollShots.length);

// anim mode via button
await page.mouse.click(navX(0.625), navY);
await page.waitForTimeout(4000);
await page.screenshot({ path: "/home/lufria/RAST/tests/e2e/tmp/probe7-anim.png" });
const animFrames = [];
for (let i = 0; i < 30; i += 1) {
  animFrames.push(createHash("md5").update(await page.screenshot({ clip: { x: content.x + 100, y: content.y + 200, width: 400, height: 300 } })).digest("hex"));
  await new Promise((r) => setTimeout(r, 40));
}
console.log("anim screenshot-distinct:", new Set(animFrames).size, "/", animFrames.length);
const castAnimStart = castFrames.length;
await page.waitForTimeout(2000);
const castAnim = castFrames.slice(castAnimStart);
console.log("anim screencast frames in 2s:", castAnim.length, "distinct:", new Set(castAnim.map((f) => createHash("md5").update(f.data).digest("hex"))).size);

// video mode
await page.mouse.click(navX(0.875), navY);
await page.waitForTimeout(5000);
await page.screenshot({ path: "/home/lufria/RAST/tests/e2e/tmp/probe7-video.png" });
const videoFrames = [];
for (let i = 0; i < 30; i += 1) {
  videoFrames.push(createHash("md5").update(await page.screenshot({ clip: { x: content.x + 100, y: content.y + 200, width: 400, height: 300 } })).digest("hex"));
  await new Promise((r) => setTimeout(r, 40));
}
console.log("video screenshot-distinct:", new Set(videoFrames).size, "/", videoFrames.length);

// websocket + xpra info
const session = await api("/api/linux-apps/session").then((r) => r.json());
const display = session?.session?.display;
try {
  const info = execFileSync("sudo", ["-n", "-u", "rast-u127", "env", "XDG_RUNTIME_DIR=/run/rast-linux/200127", "xpra", "info", "--socket-dir=/run/rast-linux/200127/sockets", `:${display}`], { encoding: "utf8", timeout: 30000, maxBuffer: 64 * 1024 * 1024 });
  writeFileSync("/home/lufria/RAST/tests/e2e/tmp/xpra-info2.txt", info);
  const frames = info.split("\n").filter((l) => /total_frames|damage\.fps|damage\.target-latency|total_pixels|pipeline_option\.0\.encoder|quality\.cur|speed\.cur/.test(l));
  console.log("xpra info frames:\n" + frames.join("\n"));
} catch (e) { console.log("xpra info err", String(e).slice(0, 200)); }
console.log("playwright websockets seen:", wsFrames, "bytes:", wsBytes);
await api("/api/linux-apps/session/close", "POST").catch(() => {});
await page.waitForTimeout(1000);
await browser.close();
server.close();
