// A web app's page (WordCraft, PdfCraft) is heard until its window has left
// the desktop, in a real browser: what it saved while the window closed is
// stored, its file and its settings.
import css from "../../src/styles/base.css";
import type { AppContext } from "../../src/core/apps";
import { mountWebPage } from "../../src/core/web-window";
import { WindowManager } from "../../src/core/wm";
import { check, finish } from "./harness";

const style = document.createElement("style");
style.textContent = css;
document.head.append(style);
const layer = document.createElement("div");
layer.style.cssText = "position:fixed;inset:0";
document.body.append(layer);

/** An app that saves a moment after the person has closed its window. */
const page = `data:text/html,${encodeURIComponent(`<script>
  const say = (message, bytes) => parent.postMessage({ rastWeb: 1, ...message }, "*", bytes);
  onmessage = ({ data }) => {
    if (data === "leave") setTimeout(() => {
      const bytes = new TextEncoder().encode("the last words").buffer;
      say({ kind: "storage", id: 1, op: "local", set: { theme: "dark" } });
      say({ kind: "save", name: "letter.txt", bytes }, [bytes]);
    }, 60);
  };
  say({ kind: "ready" });
</script>`)}`;

/** A file with its bytes at hand: the browser's own takes real time to be read, which the test's clock runs ahead of. */
class SentFile {
  constructor(
    readonly parts: ArrayBuffer[],
    readonly name: string,
  ) {}
}
globalThis.File = SentFile as unknown as typeof File;

const wm = new WindowManager(layer);
const wait = (ms: number): Promise<void> => new Promise((resolve) => setTimeout(resolve, ms));

async function run(): Promise<void> {
  const stored: string[] = [];
  const settings: unknown[] = [];
  let title = "";
  const open = wm.open({ id: "wordcraft", name: "WordCraft", icon: "file" }, null, (mount) => {
    const ctx = {
      root: mount.contentEl,
      window: mount.window,
      params: { path: "/Docs/letter.txt" },
      onDispose: mount.onDispose,
      onReopen: () => undefined,
      onPlace: () => undefined,
      events: { on: () => () => undefined, onResync: () => () => undefined },
      onRequest: () => undefined,
      saveState: () => undefined,
      setTitle: (next: string) => (title = next),
      desktop: { apps: () => [] },
      store: { get: () => ({ user: null }) },
      toast: { error: (text: string) => stored.push(`failed: ${text}`), warning: () => undefined, success: () => undefined, info: () => undefined },
      api: {
        get: async () => ({ items: {} }),
        post: async (_url: string, body: unknown) => void settings.push(body),
        downloadUrl: () => "data:text/plain,as%20it%20was",
        upload: async (folder: string, file: SentFile) => void stored.push(`${folder}/${file.name}: ${new TextDecoder().decode(file.parts[0])}`),
      },
    } as unknown as AppContext;
    const app = mountWebPage(ctx, { appId: "wordcraft", name: "WordCraft", opens: ["txt"] }, page);
    if (app.destroy) mount.onDispose(() => app.destroy?.());
  });
  for (let i = 0; i < 60 && !title.startsWith("letter.txt"); i += 1) await wait(50);
  check("the app has the file open", title.startsWith("letter.txt"), title);

  document.querySelector("iframe")?.contentWindow?.postMessage("leave", "*");
  open.close();
  await wait(1_500);
  check("the save it sent while closing is stored", stored.join() === "/Docs/letter.txt: the last words", stored);
  check("so is its setting", JSON.stringify(settings).includes('"theme":"dark"'), JSON.stringify(settings));
  check("then its page is gone", document.querySelector("iframe") === null);
}

run()
  .catch((error) => check("ran", false, error))
  .finally(() => {
    wm.destroy();
    finish();
  });
