// The file dialog (File Station in a window over the app that asks), in a
// real browser: it lists folders and the files the app opens (every file on
// request), chooses files, a folder or where to save, and resolves with that,
// or with null when closed.
import { pickDestination, pickFiles, pickSaveTarget } from "../../src/apps/files/picker";
import { dialogOpen, pickFiles as sdkPickFiles, pickFolder } from "../../src/core/ui";
import { AppLifecycle } from "../../src/components/lifecycle";
import type { AppContext } from "../../src/core/app";
import type { FileEntry } from "../../src/core/types";
import { check, finish } from "./harness";

function entry(path: string, kind: "file" | "dir", mime = "", readable = true): FileEntry {
  return { name: path.slice(path.lastIndexOf("/") + 1), path, kind, size: kind === "dir" ? 0 : 1234, modifiedAt: 1, mime, readable, writable: true };
}

const FOLDERS: Record<string, FileEntry[]> = {
  "/": [entry("/Docs", "dir")],
  "/Docs": [
    entry("/Docs/Sub", "dir"),
    entry("/Docs/Hello.md", "file", "text/markdown"),
    entry("/Docs/Report.docx", "file", "application/vnd.openxmlformats-officedocument.wordprocessingml.document"),
    entry("/Docs/photo.png", "file", "image/png"),
    entry("/Docs/Secret.md", "file", "text/markdown", false),
  ],
  "/Docs/Sub": [entry("/Docs/Sub/Notes.md", "file", "text/markdown")],
};
const asked: string[] = [];

const layer = document.createElement("div");
layer.style.cssText = "position:relative;width:1200px;height:800px";
const host = document.createElement("div");
host.className = "window is-focused";
host.style.cssText = "position:absolute;width:700px;height:500px";
const root = document.createElement("div");
host.append(root);
layer.append(host);
document.body.append(layer);
const ctx = {
  root,
  api: {
    get: async (url: string, params: { path: string }) => {
      if (url === "/api/files/roots") return [{ name: "Home", path: "/", kind: "home" }];
      if (url === "/api/files/stat") {
        const found = params.path === "/" ? entry("/", "dir") : Object.values(FOLDERS).flat().find((item) => item.path === params.path);
        if (!found) throw new Error("not found");
        return found;
      }
      if (url !== "/api/files") return {};
      asked.push(params.path);
      const items = FOLDERS[params.path] ?? [];
      return { items, page: 1, perPage: 500, total: items.length, path: params.path, breadcrumbs: [], quota: {} };
    },
  },
  store: { get: () => ({ user: { id: 1, role: "admin" }, permissions: null }), subscribe: () => () => {} },
  events: new Proxy({}, { get: () => () => () => {} }),
  toast: { error: () => {}, warning: () => {}, info: () => {}, success: () => {} },
  desktop: { apps: () => [] },
  openApp: () => {},
  onDispose: () => () => {},
  window: { isClosed: () => false, focus: () => {} },
} as unknown as AppContext;
const lifecycle = new AppLifecycle(ctx);

const settle = (ms = 80) => new Promise((resolve) => setTimeout(resolve, ms));
const dialog = () => document.querySelector<HTMLElement>(".file-dialog:not(.closing)");
const rows = () => [...(dialog()?.querySelectorAll<HTMLElement>(".fx-panel .fx-item") ?? [])];
const nameOf = (el: HTMLElement) => el.querySelector(".fx-label")?.textContent ?? "";
const labels = () => rows().map(nameOf).join(",");
const row = (label: string) => rows().find((el) => nameOf(el) === label);
const click = (label: string, init: MouseEventInit = {}) => row(label)?.dispatchEvent(new MouseEvent("click", { bubbles: true, ...init }));
const twice = (label: string) => row(label)?.dispatchEvent(new MouseEvent("dblclick", { bubbles: true }));
const button = (label: string) => [...(dialog()?.querySelectorAll<HTMLButtonElement>(".fx-pick-foot button") ?? [])].find((b) => b.textContent === label);
const box = () => dialog()?.querySelector<HTMLInputElement>(".fx-pick-name") ?? document.createElement("input");
const type = (value: string) => {
  box().value = value;
  box().dispatchEvent(new Event("input", { bubbles: true }));
};
const key = (name: string, target: Element = document.activeElement ?? document.body) =>
  target.dispatchEvent(new KeyboardEvent("keydown", { key: name, bubbles: true, cancelable: true }));
const error = () => dialog()?.querySelector(".fx-pick-error")?.textContent ?? "";
const answer = async <T>(promise: Promise<T>): Promise<T | "late"> => Promise.race([promise, settle(2000).then(() => "late" as const)]);

async function run(): Promise<void> {
  // One file, of the kinds the app opens.
  const one = pickFiles(ctx, lifecycle, { title: "Open a file in WordCraft", confirmLabel: "Open", startPath: "/Docs", accept: ".md,.docx", multiple: false });
  await settle();
  check("it starts in the given folder", asked.includes("/Docs"), asked.join(","));
  check("it is File Station over the app's window", dialog()?.querySelector(".fx-navpane") !== null && dialog()?.parentElement === layer && dialogOpen(root) && !dialogOpen(dialog()));
  check("folders, then the files the app opens", labels() === "Sub,Hello.md,Report.docx,Secret.md", labels());
  button("Open")?.click();
  await settle();
  check("Open without a file says what to do", error() === "Choose a file.", error());
  click("Secret.md");
  button("Open")?.click();
  await settle();
  check("a file the account cannot read is not handed over", error().includes("Secret.md") && dialog() !== null, error());
  click("Hello.md");
  click("Report.docx", { ctrlKey: true });
  check("one file at a time", row("Report.docx")?.getAttribute("aria-selected") === "true" && row("Hello.md")?.getAttribute("aria-selected") === "false");
  check("the chosen file is named", box().value === "Report.docx", box().value);
  const kinds = dialog()?.querySelector<HTMLSelectElement>(".fx-pick-kinds");
  if (kinds) {
    kinds.value = "all";
    kinds.dispatchEvent(new Event("change"));
  }
  await settle();
  check("every file on request", labels().includes("photo.png") && row("Report.docx")?.getAttribute("aria-selected") === "true", labels());
  twice("Hello.md");
  const first = await answer(one);
  check("a double click opens that file", Array.isArray(first) && first.length === 1 && first[0]?.path === "/Docs/Hello.md", JSON.stringify(first));
  await settle(200);
  check("the app's window is free again", !dialogOpen(root) && document.querySelector(".file-dialog") === null);

  // Several files; a folder is opened, not handed over.
  const many = pickFiles(ctx, lifecycle, { title: "Open files", confirmLabel: "Open", startPath: "/Docs", accept: "", multiple: true });
  await settle();
  check("without accept every file shows", labels().includes("photo.png") && !dialog()?.querySelector(".fx-pick-kinds"), labels());
  click("Hello.md");
  click("photo.png", { ctrlKey: true });
  check("several files are named", box().value === '"Hello.md" "photo.png"', box().value);
  click("Sub");
  button("Open")?.click();
  await settle();
  check("Open on a folder opens it", labels() === "Notes.md" && box().value === "", `${labels()} ${box().value}`);
  type('"Notes.md" "/Docs/Hello.md"');
  key("Enter", box());
  const second = await answer(many);
  check("names typed are taken", Array.isArray(second) && second.map((e) => e.path).join() === "/Docs/Sub/Notes.md,/Docs/Hello.md", JSON.stringify(second));
  await settle(200);

  // Closed without a choice.
  const none = pickFiles(ctx, lifecycle, { title: "Open", confirmLabel: "Open", startPath: "/Docs/Sub", accept: ".pdf", multiple: false });
  await settle();
  check("a folder with none of the kinds says so", (dialog()?.querySelector(".fx-empty")?.textContent ?? "").includes("No files to choose here"));
  key("Escape");
  check("Escape gives nothing", (await answer(none)) === null);
  await settle(200);

  // A folder: where File Station copies to, never inside what is copied.
  const into = pickDestination(ctx, lifecycle, { title: "Copy to", confirmLabel: "Copy here", startPath: "/Docs", exclude: new Set(["/Docs/Sub"]) });
  await settle();
  check("only folders that can be chosen", labels() === "", labels());
  check("the folder shown is named", box().value === "Docs", box().value);
  button("Copy here")?.click();
  check("it is the one chosen", (await answer(into)) === "/Docs");
  await settle(200);
  const typed = pickFolder(ctx, { startPath: "/Docs" });
  await settle();
  click("Sub");
  button("Select folder")?.click();
  check("ui.pickFolder answers the folder clicked", (await answer(typed)) === "/Docs/Sub");
  await settle(200);

  // Save as: a name, and a question before a file is replaced.
  const save = pickSaveTarget(ctx, lifecycle, { title: "Save as", name: "New.md", startPath: "/Docs" });
  await settle();
  check("it starts with the name", box().value === "New.md", box().value);
  click("Hello.md");
  button("Save")?.click();
  await settle();
  const ask = dialog()?.querySelector(".modal");
  check("replacing a file is asked about", (ask?.textContent ?? "").includes("Hello.md is already in Docs"), ask?.textContent);
  [...(ask?.querySelectorAll("button") ?? [])].find((b) => b.textContent === "Cancel")?.click();
  await settle(250);
  type("Other.md");
  button("Save")?.click();
  check("the new name is taken", (await answer(save)) === "/Docs/Other.md");
  await settle(200);

  // The SDK's ui.pickFiles: the same dialog, answering {path, name, size}.
  const sdk = sdkPickFiles(ctx, { multiple: true, accept: [".md"], startPath: "/Docs" });
  await settle();
  click("Hello.md");
  button("Choose")?.click();
  const picked = await answer(sdk);
  check("ui.pickFiles answers path, name and size", JSON.stringify(picked) === JSON.stringify([{ path: "/Docs/Hello.md", name: "Hello.md", size: 1234 }]), JSON.stringify(picked));
  await settle(200);
  const closed = sdkPickFiles(ctx);
  await settle();
  check("it comes back to where the app last chose", asked.at(-1) === "/Docs" || labels().includes("Hello.md"), asked.at(-1));
  button("Cancel")?.click();
  const nothing = await answer(closed);
  check("closing ui.pickFiles answers an empty list", Array.isArray(nothing) && nothing.length === 0, JSON.stringify(nothing));
  finish();
}

void run().catch((error: unknown) => {
  check("the test ran", false, error instanceof Error ? error.stack : error);
  finish();
});
