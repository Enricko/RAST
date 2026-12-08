// The File Station file picker a web page window shows for its app's Open
// (`pickFiles`), in a real browser: it lists folders and the files the app
// opens (every file on request), chooses one or several, and resolves with
// them, or with null when closed.
import { pickFiles } from "../../src/apps/files/picker";
import { pickFiles as sdkPickFiles } from "../../src/core/ui";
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

const host = document.createElement("div");
host.className = "window is-focused";
const root = document.createElement("div");
host.append(root);
document.body.append(host);
const ctx = {
  root,
  api: {
    get: async (_url: string, params: { path: string }) => {
      asked.push(params.path);
      const items = FOLDERS[params.path] ?? [];
      return { items, page: 1, perPage: 500, total: items.length, path: params.path, breadcrumbs: [], quota: {} };
    },
  },
  onDispose: () => () => {},
  window: { isClosed: () => false },
} as unknown as AppContext;
const lifecycle = new AppLifecycle(ctx);

const settle = (ms = 50) => new Promise((resolve) => setTimeout(resolve, ms));
const rows = () => [...root.ownerDocument.querySelectorAll<HTMLButtonElement>(".modal .picker-row")];
const labels = () => rows().map((row) => row.querySelector(".picker-row-label")?.textContent ?? "");
const row = (label: string) => rows().find((r) => r.querySelector(".picker-row-label")?.textContent === label);
const button = (label: string) => [...document.querySelectorAll<HTMLButtonElement>(".modal button")].find((b) => b.textContent === label);
const status = () => document.querySelector(".modal .picker-status")?.textContent ?? "";
const error = () => document.querySelector(".modal .form-error")?.textContent ?? "";

async function run(): Promise<void> {
  // One file, of the kinds the app opens.
  const one = pickFiles(ctx, lifecycle, { title: "Open a file in WordCraft", confirmLabel: "Open", startPath: "/Docs", accept: ".md,.docx", multiple: false });
  await settle();
  check("it starts in the given folder", asked.at(-1) === "/Docs", asked.join(","));
  check("folders, then the files the app opens", JSON.stringify(labels()) === JSON.stringify(["..", "Sub", "Hello.md", "Report.docx", "Secret.md"]), labels().join(","));
  check("a file the account cannot read is shown but not chosen", row("Secret.md")?.disabled === true);
  check("it asks for a file", status() === "Choose a file", status());
  button("Open")?.click();
  await settle();
  check("Open without a file says what to do", error() === "Choose a file to open.", error());
  row("Hello.md")?.click();
  row("Report.docx")?.click();
  check("one file at a time", row("Report.docx")?.getAttribute("aria-selected") === "true" && row("Hello.md")?.getAttribute("aria-selected") === "false");
  check("the chosen file is named", status() === "Report.docx", status());
  const every = document.querySelector<HTMLInputElement>(".modal .switch-input");
  every?.click();
  await settle();
  check("every file on request", labels().includes("photo.png") && row("Report.docx")?.getAttribute("aria-selected") === "true", labels().join(","));
  row("Hello.md")?.dispatchEvent(new MouseEvent("dblclick", { bubbles: true }));
  const first = await Promise.race([one, settle(2000).then(() => "late")]);
  check("a double click opens that file", Array.isArray(first) && first.length === 1 && first[0]?.path === "/Docs/Hello.md", JSON.stringify(first));
  await settle(200);

  // Several files; a folder opened clears what was chosen.
  const many = pickFiles(ctx, lifecycle, { title: "Open files", confirmLabel: "Open", startPath: "/Docs", accept: "", multiple: true });
  await settle();
  check("without accept every file shows", labels().includes("photo.png") && !document.querySelector(".modal .switch-input"), labels().join(","));
  row("Hello.md")?.click();
  row("photo.png")?.click();
  check("several files are chosen", status() === "2 files chosen", status());
  row("photo.png")?.click();
  check("a second click leaves it out", status() === "Hello.md", status());
  row("Sub")?.click();
  await settle();
  check("a folder opens and starts a new choice", asked.at(-1) === "/Docs/Sub" && status() === "Choose one or more files", `${asked.at(-1)} ${status()}`);
  row("Notes.md")?.click();
  button("Open")?.click();
  const second = await Promise.race([many, settle(2000).then(() => "late")]);
  check("Open hands over the chosen files", Array.isArray(second) && second.map((e) => e.path).join() === "/Docs/Sub/Notes.md", JSON.stringify(second));
  await settle(200);

  // Closed without a choice.
  const none = pickFiles(ctx, lifecycle, { title: "Open", confirmLabel: "Open", startPath: "/", accept: ".pdf", multiple: false });
  await settle();
  check("a folder with none of the kinds says so", (document.querySelector(".modal .picker-empty")?.textContent ?? "").includes("Files you put"), document.querySelector(".modal .picker-empty")?.textContent);
  button("Cancel")?.click();
  const third = await Promise.race([none, settle(2000).then(() => "late")]);
  check("Cancel gives nothing", third === null, String(third));

  // The SDK's ui.pickFiles: the same picker over the app's window, answering {path, name, size}.
  await settle(300);
  const sdk = sdkPickFiles(ctx, { multiple: true, accept: [".md"] });
  await settle(100);
  check("ui.pickFiles opens File Station's picker", document.querySelectorAll(".modal .picker-row").length > 0 && asked.at(-1) === "/", asked.at(-1));
  row("Docs")?.click();
  await settle(300);
  check("the chosen folder lists its files", labels().includes("Hello.md"), labels().join());
  row("Hello.md")?.click();
  button("Choose")?.click();
  const picked = await Promise.race([sdk, settle(2000).then(() => "late")]);
  check("ui.pickFiles answers path, name and size", Array.isArray(picked) && JSON.stringify(picked) === JSON.stringify([{ path: "/Docs/Hello.md", name: "Hello.md", size: 1234 }]), JSON.stringify(picked));
  await settle(300);
  const closed = sdkPickFiles(ctx);
  await settle(100);
  button("Cancel")?.click();
  const nothing = await Promise.race([closed, settle(2000).then(() => "late")]);
  check("closing ui.pickFiles answers an empty list", Array.isArray(nothing) && nothing.length === 0, JSON.stringify(nothing));
  finish();
}

void run().catch((error: unknown) => {
  check("the test ran", false, error instanceof Error ? error.stack : error);
  finish();
});
