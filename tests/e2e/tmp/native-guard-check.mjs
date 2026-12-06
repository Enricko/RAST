// Ad-hoc verification of the patched native-window regression guards on the
// disposable dev instance (not part of the committed matrix). Checks the DOM
// contract the Lead asked to verify:
//   - a native window body is `.linux-native-window` with an adopted canvas;
//   - it contains zero iframes / no Xpra toolbar or window decoration;
//   - the only viewer iframe is the hidden `.linux-native-session-frame`
//     transport, off-screen and outside every RAST window;
//   - no remote surface is visible anywhere outside a native window.

import { writeFileSync } from "node:fs";

import { config } from "../lib/config.mjs";
import * as host from "../lib/host.mjs";
import * as browser from "../lib/browser.mjs";
import { loginClients } from "../lib/rast-api.mjs";
import { closeAppWindows, openAppViaUi } from "../scenarios/_helpers.mjs";

const checks = [];
const check = (id, ok, detail) => {
  checks.push({ id, ok, detail });
  console.log(`${ok ? "PASS" : "FAIL"} ${id}${detail ? ` — ${detail}` : ""}`);
};

const clients = await loginClients(config);
const alice = clients.users[0];
const ctx = { mode: "native", config, host, record: (text) => console.log(`  [harness] ${text}`) };
const chromeBrowser = await browser.launchBrowser();
const desktop = await browser.openDesktop(chromeBrowser, alice);

let facts = null;
try {
  const listing = await alice.listApps();
  const apps = listing.apps ?? [];
  const app = apps.find((candidate) => /chrome/i.test(candidate.name)) ?? apps.find((candidate) => candidate.backend === "native");
  if (!app) throw new Error(`no native app installed (apps: ${apps.map((a) => `${a.id}:${a.backend}`).join(", ")})`);
  console.log(`using app ${app.id} (${app.name}, backend ${app.backend})`);

  await closeAppWindows(desktop.page, app).catch((error) => console.log(`cleanup note: ${error.message}`));
  await openAppViaUi(ctx, desktop.page, app, { timeoutMs: 240_000, client: alice });
  await desktop.page.waitForFunction(
    () => {
      const bodies = [...document.querySelectorAll(".window[data-window-id] .win-body.linux-native-window")];
      return bodies.some((body) => body.querySelector("canvas"));
    },
    undefined,
    { timeout: 120_000 },
  );

  facts = await desktop.page.evaluate(() => {
    const isVisible = (el) => {
      const rect = el.getBoundingClientRect();
      const style = getComputedStyle(el);
      return rect.width > 0 && rect.height > 0 && style.display !== "none" && style.visibility !== "hidden";
    };
    const windows = [...document.querySelectorAll(".window[data-window-id]")].map((el) => {
      const body = el.querySelector(".win-body");
      const native = !!body?.classList.contains("linux-native-window");
      const adopted = native
        ? [...body.querySelectorAll("[data-rast-native-wid]")].map((node) => ({
            wid: node.getAttribute("data-rast-native-wid"),
            canvases: [...node.querySelectorAll("canvas")].map((canvas) => ({
              width: canvas.width,
              height: canvas.height,
              visible: isVisible(canvas),
            })),
            videos: node.querySelectorAll("video").length,
            windowheads: [...node.querySelectorAll(".windowhead")].map((head) => ({
              display: getComputedStyle(head).display,
              visible: isVisible(head),
            })),
          }))
        : [];
      return {
        id: el.dataset.windowId,
        title: el.querySelector(".win-title")?.textContent?.trim() ?? "",
        native,
        iframes: body ? body.querySelectorAll("iframe").length : 0,
        starting: /^Starting\b/.test(el.querySelector(".win-title")?.textContent?.trim() ?? ""),
        problem: !!body?.querySelector(".linux-native-problem"),
        toolbarNodes: native
          ? [...body.querySelectorAll('[class*="toolbar" i], [id*="toolbar" i], .xpra-toolbar, #xpra-toolbar, .xpra-desktop')]
              .filter(isVisible)
              .map((node) => (node.id ? `#${node.id}` : `.${String(node.className).split(" ")[0]}`))
          : [],
        adopted,
      };
    });
    const sessionFrames = [...document.querySelectorAll("iframe.linux-native-session-frame")].map((iframe) => {
      const rect = iframe.getBoundingClientRect();
      const style = getComputedStyle(iframe);
      return {
        insideWindow: Boolean(iframe.closest(".window")),
        x: Math.round(rect.x),
        right: Math.round(rect.right),
        display: style.display,
        visibility: style.visibility,
      };
    });
    const straySurfaces = [...document.querySelectorAll("canvas, video")]
      .filter((el) => !el.closest(".linux-native-window") && isVisible(el))
      .map((el) => el.tagName.toLowerCase());
    return { windows, sessionFrames, straySurfaces };
  });

  const nativeWindows = facts.windows.filter((window) => window.native && !window.starting && !window.problem);
  const adopted = nativeWindows.filter((window) => window.adopted.length > 0);
  check("native-window.adopted-canvas", adopted.length >= 1 && adopted.some((window) => window.adopted.some((node) => node.canvases.some((canvas) => canvas.visible && canvas.width > 0))), nativeWindows.map((window) => `${window.id}:${window.title}`).join(", "));
  check("native-window.no-iframe", nativeWindows.length > 0 && nativeWindows.every((window) => window.iframes === 0), `iframes per window: ${nativeWindows.map((window) => window.iframes).join(",")}`);
  check("native-window.no-xpra-chrome", nativeWindows.every((window) => window.toolbarNodes.length === 0 && window.adopted.every((node) => node.windowheads.every((head) => !head.visible))), "no visible toolbar/decoration");
  check("transport.hidden-open-screen", facts.sessionFrames.length === 1, `count=${facts.sessionFrames.length}`);
  check(
    "transport.outside-windows",
    facts.sessionFrames.every((frame) => !frame.insideWindow && (frame.right <= 0 || frame.x <= -1000) && frame.display !== "none"),
    JSON.stringify(facts.sessionFrames),
  );
  check("surface.no-stray-viewer", facts.straySurfaces.length === 0, `stray=${JSON.stringify(facts.straySurfaces)}`);
} catch (error) {
  checks.push({ id: "guard-check.error", ok: false, detail: String(error?.stack ?? error) });
  console.log(`ERROR ${error?.message ?? error}`);
} finally {
  writeFileSync("/tmp/native-guard-check.json", JSON.stringify({ at: new Date().toISOString(), checks, facts }, null, 2));
  await desktop.context.close().catch(() => {});
  await chromeBrowser.close().catch(() => {});
}

const failed = checks.filter((item) => !item.ok);
console.log(`\n${checks.length - failed.length}/${checks.length} checks passed; evidence: /tmp/native-guard-check.json`);
process.exit(failed.length === 0 ? 0 : 1);
