// The page of a web app that an app package runs (the app engine), in a real
// browser: it names the package, leaves deploying and settings to it, and
// takes the app back, after which the page is Web Apps' own again.
import type { AppContext } from "../../src/core/app";
import { appPage } from "../../src/apps/studio/app";
import type { ProjectView, Release } from "../../src/apps/studio/model";
import type { Studio } from "../../src/apps/studio/studio";
import { check, finish } from "./harness";

const release = (number: number): Release =>
  ({ number, state: "ready", stage: "live", kind: "Node.js", mode: "server", command: "node server.js", publicDir: "", error: null, files: true, createdBy: "admin", createdAt: number, finishedAt: number, commit: "", image: "" }) as unknown as Release;
let project = {
  id: "a1",
  name: "Shop",
  slug: "shop",
  folder: "/projects/shop",
  gitUrl: "",
  gitBranch: "",
  deployUrl: "/app/shop/",
  deployed: true,
  stopped: false,
  status: "running",
  visibility: "public",
  domains: [],
  baseUrl: null,
  pending: true,
  liveRelease: 2,
  live: release(2),
  latest: release(2),
  staged: null,
  stagingUrl: null,
  folderError: null,
  filesFrom: "",
  previewOf: "",
  updatedAt: 1,
  runBy: "pro",
  runByName: "RAST Pro",
} as unknown as ProjectView;

const opened: string[] = [];
const changed: string[] = [];
let installed = [{ id: "pro", name: "RAST Pro" }];
let work: Promise<unknown> = Promise.resolve();
const ctx = {
  root: document.body,
  api: { get: () => Promise.resolve({ items: [release(2), release(1)], live: 2, diskBytes: 0 }) },
  toast: { success: () => undefined, info: () => undefined },
  store: { subscribe: () => () => undefined },
  desktop: { apps: () => installed },
  window: { isMinimized: () => false },
  openApp: (id: string) => opened.push(id),
} as unknown as AppContext;
const studio = {
  ctx,
  viewport: "desktop",
  projects: () => [project],
  find: () => project,
  path: (id: string, rest = "") => `/api/studio/projects/${id}${rest}`,
  keep: () => undefined,
  go: () => Promise.resolve(true),
  change: (_id: string, rest: string) => {
    changed.push(rest);
    project = { ...project, runBy: "", runByName: null };
    return Promise.resolve(project);
  },
  act: (_button: unknown, run: () => Promise<unknown>) => (work = run()),
} as unknown as Studio;

const settled = (ms = 30): Promise<void> => new Promise((done) => setTimeout(done, ms));
const page = appPage(studio, "a1", "deployments");
document.body.append(page.el);
const labels = (within: ParentNode): string[] => [...within.querySelectorAll("button, a")].map((one) => one.textContent?.trim() ?? "").filter(Boolean);
const tabs = (): string => labels(page.el.querySelector(".st-tabs")!).join();
const head = (): string[] => labels(page.el.querySelector(".st-head-actions")!);
const press = (label: string, within: ParentNode): void => [...within.querySelectorAll("button")].find((one) => one.textContent?.trim() === label)!.click();

void (async () => {
  await settled();
  const notices = page.el.querySelector(".st-notices")!;
  check("it says who runs the app", Boolean(notices.textContent?.includes("RAST Pro runs this app.")), notices.textContent);
  check("only the tabs that show something are there", tabs() === "Overview,Deployments,Logs,Terminal", tabs());
  check("it opens, and is not deployed from here", head().includes("Open") && !head().some((one) => /deploy/i.test(one)), head().join());
  const rows = page.el.querySelector(".st-tab")!;
  check("its deployments are listed", Boolean(rows.textContent?.includes("#1") && rows.textContent.includes("#2")), rows.textContent);
  check("and are not made live from here", !labels(rows).includes("Roll back"), labels(rows).join());
  press("Open RAST Pro", notices);
  check("the package's window opens", opened.join() === "pro", opened.join());

  press("Take it back…", notices);
  await settled();
  const dialog = document.querySelector('[role="dialog"], [role="alertdialog"], dialog')!;
  check("taking it back asks first, and says it stays online", Boolean(dialog?.textContent?.includes("Take Shop back?") && dialog.textContent.includes("stays online")), dialog?.textContent);
  check("nothing happened before the answer", changed.length === 0, changed.join());
  press("Take back", dialog);
  await settled();
  await work;
  check("Web Apps takes it back", changed.join() === "/take-back", changed.join());
  page.update!();
  await settled();
  check("all of Web Apps' tabs are back", tabs() === "Overview,Deployments,Domains,Variables,Database,Logs,Terminal,Settings", tabs());
  check("and Deploy too", head().some((one) => /deploy/i.test(one)), head().join());
  check("the note about the package is gone", !page.el.querySelector(".st-notices")!.textContent?.includes("RAST Pro"));

  // The package is gone: the app is still shown as it is, to be taken back.
  project = { ...project, runBy: "pro", runByName: null };
  installed = [];
  page.update!();
  await settled();
  const gone = page.el.querySelector(".st-notices")!;
  check("a package that is gone is said", Boolean(gone.textContent?.includes("no longer installed")) && !labels(gone).some((one) => one.startsWith("Open")), gone.textContent);
  check("and the app can be taken back", labels(gone).includes("Take it back…"), labels(gone).join());
  page.dispose?.();
})()
  .catch((error) => check("the run finished", false, error instanceof Error ? error.stack : error))
  .finally(finish);
