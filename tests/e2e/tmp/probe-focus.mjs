import { readSecrets, resolveCredentials, launchBrowser, newClientContext, formLogin, launchApp, waitForAdoptedWindows, windowsInfo, sleep } from "../clipboard/lib.mjs";
import { calibratePage, detectControlledPage, clickRemotePage, waitForWindowTitle, installTitleObserver } from "../clipboard/lib.mjs";
import { join } from "node:path";

const creds = resolveCredentials(readSecrets("/home/lufria/.config/rast-test/creds"), "t-alice", "t-admin");
const browser = await launchBrowser({ headless: true });
const ctx = await newClientContext(browser, { baseUrl: "https://desktop.lufria.tech", mac: false });
const page = ctx.page;
const t0 = Date.now();
await formLogin(page, { baseUrl: "https://desktop.lufria.tech", credentials: creds.user });
console.log("login", Date.now()-t0);
let wins = [];
try { wins = await waitForAdoptedWindows(page, { min: 1, timeoutMs: 8000 }); } catch { wins = []; }
if (!wins.length) {
  await launchApp(page);
  wins = await waitForAdoptedWindows(page, { min: 1, timeoutMs: 300000 });
}
const win = wins[wins.length-1];
console.log("window", win.id, "at", Date.now()-t0);
await installTitleObserver(page);
const server = await import("../clipboard/lib.mjs").then(m => m.startPageServer({ port: 8796, routes: { "/clipboard-page.html": "/home/lufria/RAST/tests/e2e/clipboard/clipboard-page.html" } }));
const url = `${server.url("/clipboard-page.html")}?run=probe&role=A`;
const box = await page.evaluate((id)=>{const e=document.querySelector(`.window[data-window-id="${id}"]`);const r=e.getBoundingClientRect();return {x:r.x,y:r.y,width:r.width,height:r.height};}, win.id);
for (const attempt of [["Alt+D", ()=>page.keyboard.press("Alt+KeyD")], ["pointer", ()=>page.mouse.click(box.x+box.width*0.45, box.y+72)]]) {
  await page.mouse.click(box.x+box.width/2, box.y+box.height-60).catch(()=>{});
  await sleep(250); await attempt[1](); await sleep(350);
  await page.keyboard.type(url, {delay:8}); await sleep(120); await page.keyboard.press("Enter");
  const started = Date.now();
  while (Date.now()-started < 20000) { const d = await detectControlledPage(page, win.id).catch(()=>null); if (d?.ok) { console.log("nav ok via", attempt[0], Date.now()-started, "ms"); break; } await sleep(250); }
}
let layout = await calibratePage(page, win.id);
console.log("layout content", JSON.stringify(layout?.content));

async function pressAndCheck(label, fn) {
  await clickRemotePage(page, layout, {}).catch((e)=>console.log("click err", e.message));
  await sleep(300);
  const before = await page.evaluate(()=>performance.now());
  await page.keyboard.press("Control+KeyA"); await page.keyboard.press("Backspace"); await sleep(200);
  const before2 = await page.evaluate(()=>performance.now());
  await page.keyboard.press("KeyQ");
  const w = await waitForWindowTitle(page, win.id, (t)=>t.startsWith("INPUT:"), {timeoutMs: 4000, pollMs: 20});
  console.log(label, "=>", JSON.stringify(w.title), "ok=", String(w.title).startsWith("INPUT:"));
  await page.evaluate((x)=>{ document.title; }, before);
  return String(w.title).startsWith("INPUT:");
}

const results = {};
results.plain = await pressAndCheck("plain");
// install rAF loops in main doc + viewer iframe
await page.evaluate(() => {
  const frame = document.querySelector("iframe.linux-native-session-frame");
  window.__rafCount = {main:0, viewer:0, stop:false};
  const tick = () => { if (window.__rafCount.stop) return; window.__rafCount.main++; requestAnimationFrame(tick); };
  requestAnimationFrame(tick);
  const vw = frame?.contentWindow;
  if (vw) { const vt = () => { if (window.__rafCount.stop) return; window.__rafCount.viewer++; vw.requestAnimationFrame(vt); }; vw.requestAnimationFrame(vt); }
});
results.withRaf = await pressAndCheck("withRaf");
// install sendKey wrapper
await page.evaluate(() => {
  const frame = document.querySelector("iframe.linux-native-session-frame");
  const shim = frame?.contentWindow?.RASTNative;
  if (shim && typeof shim.sendKey === "function") {
    window.__sendCalls = [];
    const original = shim.sendKey.bind(shim);
    shim.sendKey = function(pressed, init) { if (pressed) window.__sendCalls.push(init?.key ?? "?"); return original(pressed, init); };
    window.__shimWrapped = true;
  } else { window.__shimWrapped = false; }
});
results.withWrapper = await pressAndCheck("withWrapper");
console.log("sendCalls:", await page.evaluate(()=>window.__sendCalls?.length), "wrapped:", await page.evaluate(()=>window.__shimWrapped));
console.log(JSON.stringify(results));
await server.close().catch(()=>{});
await ctx.context?.close?.().catch?.(()=>{});
await browser.close().catch(()=>{});
process.exit(0);
