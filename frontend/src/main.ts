// RAST web entry point: load design system styles and start the desktop shell.
//
// Styles are imported in cascade order: the base design system first, then the
// shell, then application-specific styles (apps.css is owned by the app team).
// A style sheet of one app alone is imported by that app and loads with it,
// after these.

import "./styles/base.css";
import "./styles/shell.css";
import "./styles/apps.css";
import "./styles/theme.css";
import "./styles/desktop.css";
import "./styles/tokens.css";
import "./styles/controls.css";
import "./styles/taskbar.css";
import "./styles/widgets.css";
import "./styles/responsive.css";
import "./styles/snap.css";
import "./styles/cli-asks.css";
import "./styles/switcher.css";
import "./styles/start-menu.css";
import "./styles/taskbar-edges.css";
import "./styles/files-explorer.css";
import { startDisplay } from "./core/display";
import { boot } from "./shell";
import { shareTokenFromPath } from "./apps/files/share-links";
import { loadPart } from "./core/parts";
import { countChanges } from "./core/requests";

// Size the desktop (resolution / scale) before anything renders.
startDisplay();

const SPLASH_TIMEOUT_MS = 12_000;

function dismissSplash(): void {
  document.body.classList.add("app-ready");
  const splash = document.getElementById("boot-splash");
  if (splash) {
    window.setTimeout(() => splash.remove(), 460);
  }
}

function fatalFallback(error: unknown): void {
  const app = document.getElementById("app");
  if (!app) return;
  app.replaceChildren();
  app.className = "auth-shell";
  const card = document.createElement("div");
  card.className = "auth-card auth-card-fatal";
  const title = document.createElement("h1");
  title.className = "auth-title";
  title.textContent = "RAST could not start";
  const detail = document.createElement("div");
  detail.className = "auth-subtitle";
  detail.textContent = error instanceof Error ? error.message : "Unexpected startup error";
  const retry = document.createElement("button");
  retry.className = "btn btn-primary";
  retry.type = "button";
  retry.textContent = "Reload";
  retry.addEventListener("click", () => window.location.reload());
  card.append(title, detail, retry);
  app.appendChild(card);
}

const app = document.getElementById("app");
const shareToken = shareTokenFromPath(window.location.pathname);
if (app && shareToken) {
  // A share link: its own small page, without signing in or the desktop.
  void loadPart(() => import("./apps/files/share-page"))
    .then(({ mountSharePage }) => mountSharePage(app, shareToken))
    .catch(fatalFallback)
    .finally(dismissSplash);
} else if (app) {
  bootstrap();
} else {
  dismissSplash();
}

function bootstrap(): void {
  countChanges();
  const failsafe = window.setTimeout(dismissSplash, SPLASH_TIMEOUT_MS);
  boot(document.getElementById("app") as HTMLElement)
    .then(() => {
      window.clearTimeout(failsafe);
      dismissSplash();
    })
    .catch((error: unknown) => {
      window.clearTimeout(failsafe);
      console.error("RAST failed to start", error);
      dismissSplash();
      fatalFallback(error);
    });
}
