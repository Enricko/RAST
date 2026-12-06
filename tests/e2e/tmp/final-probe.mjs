// Final short confirmation on build 951c15a: focus/typing + one clipboard pass each way.
import { readSecrets, resolveCredentials, launchBrowser, newClientContext, formLogin, launchApp,
  waitForAdoptedWindows, calibratePage, detectControlledPage, clickRemotePage, installTitleObserver,
  titleLog, pageNow, waitForWindowTitle, sha8, writeLocalClipboard, waitForLocalClipboard,
  loopbackApi, discoverIdentity, remoteClipboardText, sleep, startPageServer, windowsInfo } from "../clipboard/lib.mjs";
import { join } from "node:path";
const BASE="https://desktop.lufria.tech";
const creds=resolveCredentials(readSecrets("/home/lufria/.config/rast-test/creds"),"t-alice","t-admin");
const out={checks:[],numbers:{}};
const ck=(id,ok,ev)=>{out.checks.push({id,status:ok?"PASS":"FAIL",evidence:ev});console.log(`${ok?"PASS":"FAIL"} ${id} — ${ev}`);};
const browser=await launchBrowser({headless:true});
const client=await newClientContext(browser,{baseUrl:BASE,mac:false});
const page=client.page; const cdp=await client.context.newCDPSession(page); await cdp.send("Network.enable");
const t0=Date.now();
await formLogin(page,{baseUrl:BASE,credentials:creds.user});
const api=await loopbackApi(creds.user);
let ident=await discoverIdentity(api);
out.release=(await import("node:child_process")).execFileSync("/usr/local/bin/rast",["version"],{encoding:"utf8"}).split("\n")[0];
let wins=[]; try{wins=await waitForAdoptedWindows(page,{min:1,timeoutMs:6000});}catch{wins=[];}
if(!wins.length){await launchApp(page);wins=await waitForAdoptedWindows(page,{min:1,timeoutMs:300000});}
const win=wins[wins.length-1]; out.window=win.id;
await installTitleObserver(page);
const server=await startPageServer({port:8795,routes:{"/clipboard-page.html":"/home/lufria/RAST/tests/e2e/clipboard/clipboard-page.html"}});
const url=`${server.url("/clipboard-page.html")}?run=final-${Date.now()}&role=A`;
const box=await page.evaluate((id)=>{const e=document.querySelector(`.window[data-window-id="${id}"]`);const r=e.getBoundingClientRect();return {x:r.x,y:r.y,width:r.width,height:r.height};},win.id);
let layout=null;
for(const [name,focus] of [["Alt+D",()=>page.keyboard.press("Alt+KeyD")],["pointer",()=>page.mouse.click(box.x+box.width*0.45,box.y+72)]]){
  await page.mouse.click(box.x+box.width/2,box.y+box.height-60).catch(()=>{});
  await sleep(250); await focus(); await sleep(400);
  await page.keyboard.type(url,{delay:8}); await sleep(120); await page.keyboard.press("Enter");
  const started=Date.now(); let det=null;
  while(Date.now()-started<15000){det=await detectControlledPage(page,win.id).catch(()=>null); if(det?.ok)break; await sleep(250);}
  if(det?.ok){layout=det.layout; out.nav=name; break;}
}
if(!layout) throw new Error("controlled page did not load");
// focus/typing probe
await clickRemotePage(page,layout,{});
await page.keyboard.press("Control+KeyA"); await page.keyboard.press("Backspace"); await sleep(250);
const beforeType=await pageNow(page);
await page.keyboard.press("KeyQ");
const typed=await waitForWindowTitle(page,win.id,(t)=>t.includes("INPUT:q")||t.includes("INPUT:Q"),{timeoutMs:8000,pollMs:20});
ck("focus-and-typing", Boolean(typed.title?.includes("INPUT:q")||typed.title?.includes("INPUT:Q")), `title=${JSON.stringify(typed.title)} nav=${out.nav}`);
// local -> remote paste (unicode)
const uni=`FINAL ⇄ ünïcødé ✓ ${Date.now().toString(36)}`;
await clickRemotePage(page,layout,{}); await page.keyboard.press("Control+KeyA"); await sleep(120);
const wrote=await writeLocalClipboard(page,uni); await sleep(150);
const tPaste=await pageNow(page); await page.keyboard.press("Control+KeyV");
const paste=await waitForWindowTitle(page,win.id,(t)=>t.includes(`PASTED:${uni}`),{timeoutMs:15000,pollMs:25});
const plog=await titleLog(page,win.id);
ck("local-to-remote", Boolean(paste.title?.includes(`PASTED:${uni}`)), `wrote=${wrote} title=${JSON.stringify(paste.title)} latency=${plog?.at!=null?Math.round(plog.at-tPaste):"?"}ms`);
// remote -> local copy
await clickRemotePage(page,layout,{}); await page.keyboard.press("Control+KeyA"); await sleep(200); await page.keyboard.press("Control+KeyC");
const copyTitle=await waitForWindowTitle(page,win.id,(t)=>t.includes(`COPIED:${sha8(uni)}|${uni.length}`),{timeoutMs:10000,pollMs:25});
const clip=await waitForLocalClipboard(page,uni,{timeoutMs:12000});
ident=await discoverIdentity(api); const x11=remoteClipboardText(ident);
ck("remote-to-local", Boolean(copyTitle.title?.includes(`COPIED:${sha8(uni)}`)&&clip.ok&&x11.text===uni), `title=${JSON.stringify(copyTitle.title)} browserClipboard=${clip.ok} xclip=${x11.text===uni}`);
await page.screenshot({path:`/home/lufria/RAST/tests/e2e/results/final-confirm-951c15a.png`,animations:"disabled"}).catch(()=>{});
const res={...out,deployed:{release:out.release,prewarm:(await api.nativeSession().catch(()=>null))?.session?true:null},session:ident.session,ranAt:new Date().toISOString()};
console.log(JSON.stringify({release:res.release,session:res.session,checks:res.checks},null,1));
(await import("node:fs")).writeFileSync("/home/lufria/RAST/tests/e2e/results/final-confirm-951c15a.json",JSON.stringify(res,null,2));
// cleanup
for(const run of (await api.nativeSession().catch(()=>null))?.session?.apps??[]) if(run.status==="running") await api.closeNativeRun(run.runId).catch(()=>{});
await api.closeNativeSession().catch(()=>{});
for(let i=0;i<20;i++){const s=await api.nativeSession().catch(()=>null); if(!s?.session)break; await sleep(500);}
await server.close().catch(()=>{}); await client.context.close().catch(()=>{}); await browser.close().catch(()=>{});
process.exit(out.checks.some(c=>c.status==="FAIL")?1:0);
