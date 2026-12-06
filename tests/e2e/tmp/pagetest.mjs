import { chromium } from "playwright";
const browser = await chromium.launch({ headless: true, executablePath: "/home/lufria/.cache/ms-playwright/chromium-1248/chrome-linux64/chrome", args:["--no-sandbox"] });
const context = await browser.newContext();
const page = await context.newPage();
page.on("pageerror", e => console.log("PAGEERROR", String(e)));
page.on("console", m => { if (m.type()==="error") console.log("CONSOLE-ERR", m.text()); });
await page.goto("file:///home/lufria/RAST/tests/e2e/clipboard/clipboard-page.html");
await page.waitForTimeout(200);
console.log("initial title:", JSON.stringify(await page.title()));
await page.click("#field");
await page.keyboard.type("abc");
await page.waitForTimeout(150);
console.log("after type:", JSON.stringify(await page.title()));
await page.keyboard.press("Control+KeyA");
await page.waitForTimeout(500);
console.log("after ctrl+a:", JSON.stringify(await page.title()));
await page.keyboard.press("Control+KeyC");
await page.waitForTimeout(200);
console.log("after ctrl+c:", JSON.stringify(await page.title()));
const expectedHash = (await import("node:crypto")).createHash("sha256").update("abc").digest("hex").slice(0,8);
console.log("expected sha8(abc):", expectedHash);
// synthetic paste (validates the paste handler + sha256 of unicode text)
const uni = "RAST ⇄ ünïcødé テスト 🚀";
await page.evaluate((text) => {
  const dt = new DataTransfer();
  dt.setData("text/plain", text);
  document.getElementById("field").dispatchEvent(new ClipboardEvent("paste", { clipboardData: dt, bubbles: true, cancelable: true }));
}, uni);
await page.waitForTimeout(150);
console.log("after synthetic paste:", JSON.stringify(await page.title()));
// cut: select all then dispatch cut with data (simulate browser)
await page.evaluate(() => {
  const field = document.getElementById("field");
  field.focus();
  field.select();
  const dt = new DataTransfer();
  dt.setData("text/plain", field.value);
  field.dispatchEvent(new ClipboardEvent("cut", { clipboardData: dt, bubbles: true, cancelable: true }));
  // simulate the browser default action of cut
  field.setRangeText("", 0, field.value.length, "end");
  field.dispatchEvent(new InputEvent("input", { inputType: "deleteByCut", bubbles: true }));
});
await page.waitForTimeout(200);
console.log("after synthetic cut:", JSON.stringify(await page.title()));
// undo/redo via keyboard on real editable textarea
await page.click("#field");
await page.keyboard.type("xyz");
await page.waitForTimeout(100);
await page.keyboard.press("Control+KeyZ");
await page.waitForTimeout(200);
console.log("after undo:", JSON.stringify(await page.title()));
await page.keyboard.press("Control+Shift+KeyZ");
await page.waitForTimeout(200);
console.log("after redo:", JSON.stringify(await page.title()));
// second window via click
const popupPromise = context.waitForEvent("page", { timeout: 4000 }).catch(() => null);
await page.click("#new-window");
const popup = await popupPromise;
await page.waitForTimeout(300);
console.log("after new-window click title:", JSON.stringify(await page.title()), "popup:", Boolean(popup));
if (popup) { await popup.waitForLoadState().catch(()=>{}); console.log("popup title:", JSON.stringify(await popup.title())); console.log("popup url:", popup.url()); }
await browser.close();
