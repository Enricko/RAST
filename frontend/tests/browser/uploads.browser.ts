// File Station's upload queue in a real browser: each file goes to the folder
// it was dropped in, what failed stays with its reason, and Cancel ends an
// upload whether it runs, waits or asks about a name that is taken.
import { UploadManager } from "../../src/apps/files/upload";
import { AppLifecycle } from "../../src/components/lifecycle";
import type { AppContext } from "../../src/core/app";
import { ApiError } from "../../src/core/api";
import type { FileEntry } from "../../src/core/types";
import { check, finish } from "./harness";

const root = document.createElement("div");
document.body.append(root);
const settle = (ms = 30) => new Promise((resolve) => setTimeout(resolve, ms));

const landed: string[] = [];
/** How each upload ends: "ok", or the error it fails with. */
const outcomes: Record<string, ApiError> = {
  "read-only.txt": new ApiError(403, "forbidden", "write permission required"),
  "too-big.txt": new ApiError(413, "payload_too_large", "the file is larger than the upload limit"),
  "taken.txt": new ApiError(409, "conflict", "a file with that name already exists"),
};
const ctx = {
  root,
  api: {
    upload: (dir: string, file: File, options: { signal: AbortSignal; name: string }) =>
      new Promise<FileEntry>((resolve, reject) => {
        const timer = setTimeout(() => {
          const error = outcomes[options.name];
          if (error) {
            reject(error);
            return;
          }
          landed.push(`${dir}/${options.name}`);
          resolve({} as FileEntry);
        }, 100);
        options.signal.addEventListener("abort", () => {
          clearTimeout(timer);
          reject(new ApiError(0, "aborted", "Upload cancelled"));
        });
      }),
  },
  toast: { error: () => {}, warning: () => {}, info: () => {}, success: () => {} },
  onDispose: () => () => {},
  window: { isClosed: () => false },
} as unknown as AppContext;

let shown = "/A";
const uploads = new UploadManager(ctx, new AppLifecycle(ctx), {
  currentDir: () => shown,
  onUploaded: () => {},
  onDrained: () => {},
});
root.append(uploads.el);
const file = (name: string) => new File(["x"], name);
const rows = () => [...uploads.el.querySelectorAll<HTMLElement>(".upload-item")];
const row = (name: string) => rows().find((el) => el.querySelector(".upload-name")?.textContent === name);
const state = (name: string) => row(name)?.querySelector(".upload-state")?.textContent ?? "";
const buttons = (name: string) =>
  [...(row(name)?.querySelectorAll<HTMLButtonElement>("button") ?? [])].filter((b) => !b.classList.contains("hidden"));
const head = () => uploads.el.querySelector(".upload-head-text")?.textContent ?? "";
const hidden = () => uploads.el.classList.contains("hidden");

async function run(): Promise<void> {
  uploads.enqueue([file("a1.txt"), file("a2.txt")]);
  await settle(120);
  check("a waiting file can be cancelled by name", buttons("a2.txt")[0]?.textContent === "Cancel", buttons("a2.txt")[0]?.outerHTML);
  // Another folder is open by the time the next files are dropped.
  shown = "/B";
  uploads.enqueue([file("b1.txt")]);
  check("files added later leave the finished ones finished", /^Done/.test(state("a1.txt")), state("a1.txt"));
  await settle(300);
  check("each file lands in the folder it was dropped in", landed.join() === "/A/a1.txt,/A/a2.txt,/B/b1.txt", landed.join());

  uploads.enqueue([file("read-only.txt"), file("too-big.txt"), file("fine.txt")], "/shared/docs");
  await settle(400);
  check("a folder that is only read says so", /not change what is in it/.test(state("read-only.txt")), state("read-only.txt"));
  check("a size limit is not called a full quota", /larger than the upload limit/.test(state("too-big.txt")), state("too-big.txt"));
  await settle(4200);
  check("what failed stays until it is dismissed", !hidden() && rows().length === 2 && !row("fine.txt"), `${hidden()} ${head()}`);
  for (const name of ["read-only.txt", "too-big.txt"]) buttons(name)[0]?.click();
  check("dismissing the last one closes the list", hidden() && rows().length === 0);

  uploads.enqueue([file("c1.txt"), file("c2.txt")]);
  await settle();
  buttons("c1.txt")[0]?.click();
  await settle();
  check("a running upload can be cancelled", state("c1.txt") === "Cancelled", state("c1.txt"));
  await settle(150);
  check("and the next one goes on", /^Done/.test(state("c2.txt")), state("c2.txt"));

  uploads.enqueue([file("taken.txt"), file("c3.txt")]);
  await settle(150);
  const asks = () => [...document.querySelectorAll(".modal-backdrop:not(.modal-leaving)")].filter((el) => /already exists/.test(el.textContent ?? ""));
  check("a taken name asks, naming the folder", asks().length === 1 && /“B”/.test(asks()[0]?.textContent ?? ""), asks()[0]?.textContent);
  [...uploads.el.querySelectorAll<HTMLButtonElement>("button")].find((b) => b.textContent === "Cancel all")?.click();
  await settle(60);
  check("Cancel all takes the question back too", asks().length === 0 && /^Uploads finished/.test(head()), `${asks().length} ${head()}`);
  finish();
}
void run();
