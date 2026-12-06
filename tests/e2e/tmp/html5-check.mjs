import { chromium } from 'playwright';
const COOKIE = process.argv[2];
const KEY = process.argv[3];
const BASE = 'https://desktop.lufria.tech';
const browser = await chromium.launch({ headless: true, executablePath: '/home/lufria/.cache/ms-playwright/chromium-1248/chrome-linux64/chrome' });
const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 }, ignoreHTTPSErrors: false });
await ctx.addCookies([{ name: 'rast_session', value: COOKIE, domain: 'desktop.lufria.tech', path: '/', secure: true, httpOnly: true, sameSite: 'Lax' }]);
const page = await ctx.newPage();
const logs = [];
page.on('console', m => logs.push(`[${m.type()}] ${m.text()}`.slice(0, 300)));
page.on('pageerror', e => logs.push(`[pageerror] ${e.message}`.slice(0, 300)));
const ws = [];
page.on('websocket', w => { ws.push(w.url()); });
try {
  await page.goto(`${BASE}/linux-apps/session/${KEY}/`, { waitUntil: 'domcontentloaded', timeout: 30000 });
} catch (e) { console.log('GOTO_ERR', e.message.slice(0,200)); }
await page.waitForTimeout(12000);
const state = await page.evaluate(() => ({
  url: location.href,
  title: document.title,
  winNodes: document.querySelectorAll('.xpra-window, .window, [class*="window"]').length,
  canvasCount: document.querySelectorAll('canvas').length,
  bodyLen: document.body ? document.body.innerHTML.length : 0,
  bodyStart: document.body ? document.body.innerHTML.slice(0, 200) : '',
}));
console.log(JSON.stringify({ state, wsCount: ws.length, ws: ws.slice(0,3), logs: logs.slice(0, 12) }, null, 1));
await page.screenshot({ path: '/tmp/html5-test.png', fullPage: false });
await browser.close();
