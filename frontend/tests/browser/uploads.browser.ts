// File Station's upload queue in a real browser: each file goes to the folder
// it was dropped in, a few at a time, whole folders with what is in them; what
// failed stays with its reason, Cancel ends an upload whether it runs, waits
// or asks about a name that is taken, and one answer can count for all.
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
  "t1.txt": new ApiError(409, "conflict", "a file with that name already exists"),
  "t2.txt": new ApiError(409, "conflict", "a file with that name already exists"),
  "t3.txt": new ApiError(409, "conflict", "a file with that name already exists"),
};
/** The most uploads there were at once, and the folders that were made. */
let running = 0;
let most = 0;
const made: string[] = [];
const ctx = {
  root,
  api: {
    get: () => Promise.resolve({ items: ["t1.txt", "t2.txt", "t2 (2).txt"].map((name) => ({ name })) }),
    post: async (_path: string, body: { path: string }) => {
      await settle(20);
      if (body.path === "/B/Trip/there") throw new ApiError(409, "conflict", "already exists");
      made.push(body.path);
    },
    upload: (dir: string, file: File, options: { signal: AbortSignal; name: string; overwrite?: boolean }) =>
      new Promise<FileEntry>((resolve, reject) => {
        running += 1;
        most = Math.max(most, running);
        const done = () => (running -= 1);
        const timer = setTimeout(() => {
          done();
          const error = options.overwrite ? undefined : outcomes[options.name];
          if (error) {
            reject(error);
            return;
          }
          landed.push(`${dir}/${options.name}`);
          resolve({} as FileEntry);
        }, 100);
        options.signal.addEventListener("abort", () => {
          clearTimeout(timer);
          done();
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
  uploads.enqueue([file("a1.txt"), file("a2.txt"), file("a3.txt"), file("a4.txt"), file("a5.txt")]);
  await settle(50);
  check("a few go at once and the others wait", state("a4.txt") === "Queued" && state("a3.txt") !== "Queued", state("a4.txt"));
  check("a waiting file can be cancelled by name", buttons("a4.txt")[0]?.textContent === "Cancel", buttons("a4.txt")[0]?.outerHTML);
  buttons("a4.txt")[0]?.click();
  await settle(70);
  // Another folder is open by the time the next files are dropped.
  shown = "/B";
  uploads.enqueue([file("b1.txt")]);
  check("files added later leave the finished ones finished", /^Done/.test(state("a1.txt")), state("a1.txt"));
  await settle(300);
  check("each file lands in the folder it was dropped in", landed.join() === "/A/a1.txt,/A/a2.txt,/A/a3.txt,/A/a5.txt,/B/b1.txt", landed.join());
  check("never more than three at once", most === 3, String(most));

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

  // A folder: its folders once each, an empty one too, one that is there
  // already, and nothing of what a Mac or Windows leaves in it.
  landed.length = 0;
  const inTrip = (path: string) => ({ file: file(path.split("/").pop() ?? ""), path: `Trip/${path}` });
  uploads.enqueueTree(
    { files: [inTrip("there/p3.txt"), inTrip("2026/p10.txt"), inTrip("2026/p2.txt"), inTrip("2026/p1.txt"), inTrip(".DS_Store")], folders: ["Trip", "Trip/2026", "Trip/there", "Trip/empty"] },
    "/B",
  );
  await settle(500);
  check("a folder's files land in it", landed.sort().join() === "/B/Trip/2026/p1.txt,/B/Trip/2026/p10.txt,/B/Trip/2026/p2.txt,/B/Trip/there/p3.txt", landed.join());
  check("each folder is made once, the empty one too", [...made].sort().join() === "/B/Trip,/B/Trip/2026,/B/Trip/empty", made.join());
  const listed = rows().map((el) => el.querySelector(".upload-name")?.textContent ?? "").filter((name) => name.startsWith("Trip/"));
  check("the list names files with their folder, in order", listed.join() === "Trip/2026/p1.txt,Trip/2026/p2.txt,Trip/2026/p10.txt,Trip/there/p3.txt", listed.join());

  // Three taken names, one answer.
  landed.length = 0;
  const press = (label: string) => [...(asks()[0]?.querySelectorAll("button") ?? [])].find((b) => b.textContent === label)?.click();
  uploads.enqueue([file("t1.txt"), file("t2.txt"), file("t3.txt")]);
  await settle(200);
  check("one question at a time", asks().length === 1, String(asks().length));
  asks()[0]?.querySelector<HTMLInputElement>("input[type=checkbox]")?.click();
  press("Keep both");
  await settle(500);
  check("an answer for all is asked once", asks().length === 0, asks()[0]?.textContent);
  check("both are kept under names that are free", landed.sort().join() === "/B/t1 (2).txt,/B/t2 (3).txt,/B/t3 (2).txt", landed.join());
  landed.length = 0;
  uploads.enqueue([file("t1.txt")]);
  await settle(200);
  check("the next time it asks again", asks().length === 1, String(asks().length));
  press("Overwrite");
  await settle(200);
  check("and overwrites when told to", landed.join() === "/B/t1.txt", landed.join());
  finish();
}
void run();
