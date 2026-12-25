// The Control Panel in a real browser: a page left while it still loads stays
// out of the one that is open by then, a failed save says why, a quota that
// was not touched is not changed, and a double-click opens one editor.
import { controlPanelApp } from "../../src/apps/controlpanel/index";
import type { AppContext } from "../../src/core/app";
import { ApiError } from "../../src/core/api";
import { check, finish } from "./harness";

const root = document.createElement("div");
document.body.append(root);
const settle = (ms = 40) => new Promise((resolve) => setTimeout(resolve, ms));

const QUOTA = 1_234_567_890;
const user = {
  id: 7,
  username: "budi",
  displayName: "Budi",
  role: "user",
  active: true,
  quotaBytes: QUOTA,
  usedBytes: 0,
  mustChangePassword: false,
  twoFactorEnabled: false,
  createdAt: 1,
  lastLoginAt: null,
  groups: [],
  groupIds: [],
};
const page = (items: unknown[]) => ({ items, page: 1, perPage: 100, total: items.length });
const disk = { path: "/", totalBytes: 100, usedBytes: 50, availableBytes: 50 };
const group = { id: 3, name: "Design", description: "", memberCount: 0, folderRuleCount: 0, appRuleCount: 0, members: [], folderRules: [], appRules: [] };
const ANSWERS: Record<string, unknown> = {
  "/api/system/info": { counts: { admins: 2 }, storage: disk, dataDisk: disk, server: {} },
  "/api/settings/storage": {
    dataDir: "/data",
    storageDir: "/s",
    homesDir: "/s/homes",
    sharedDir: "/s/shared",
    trashDir: "/s/trash",
    usedBytes: 1,
    homes: ["budi"],
    sharedFolders: [],
    filesystem: disk,
  },
  "/api/users": page([user]),
  "/api/groups": page([group]),
  "/api/groups/3": group,
  "/api/shares": [],
};
/** Slow answers, by address: what a busy server does. */
const slow = new Map<string, number>();
const sent: Array<{ url: string; body: Record<string, unknown> }> = [];
let failure: ApiError | null = null;
const ctx = {
  root,
  params: {},
  api: {
    get: async (url: string) => {
      await settle(slow.get(url) ?? 1);
      if (!(url in ANSWERS)) throw new ApiError(404, "not_found", "not found");
      return structuredClone(ANSWERS[url]);
    },
    patch: async (url: string, body: Record<string, unknown>) => {
      if (failure) throw failure;
      sent.push({ url, body });
      return {};
    },
  },
  store: { get: () => ({ user: { id: 1, username: "admin", displayName: "Admin", role: "admin" }, permissions: null }), isAdmin: () => true, subscribe: () => () => {} },
  events: new Proxy({}, { get: () => () => () => {} }),
  toast: { error: () => {}, warning: () => {}, info: () => {}, success: () => {} },
  desktop: { apps: () => [] },
  setTitle: () => {},
  saveState: () => {},
  openApp: () => {},
  refreshUser: async () => {},
  dialog: () => ({ opened: () => {}, closed: () => {}, update: () => {} }),
  onDialog: () => () => {},
  onPlace: () => () => {},
  onReopen: () => () => {},
  onDispose: () => () => {},
  window: { isClosed: () => false, focus: () => {} },
} as unknown as AppContext;

const text = () => root.querySelector(".cp-content")?.textContent ?? "";
const open = (title: string) => root.querySelector<HTMLButtonElement>(`.cp-nav-item[title="${title}"]`)?.click();
const dialogs = () => [...document.querySelectorAll<HTMLElement>(".modal-backdrop:not(.modal-leaving)")];
const button = (label: string, within: ParentNode = document) =>
  [...within.querySelectorAll<HTMLButtonElement>("button")].find((b) => b.textContent?.trim() === label);

async function run(): Promise<void> {
  await controlPanelApp.mount(ctx);

  slow.set("/api/settings/storage", 200);
  open("Storage");
  await settle(20);
  open("Shared folders");
  await settle(100);
  check("the page chosen last is shown", /No shared folders yet/.test(text()), text());
  await settle(200);
  check("a page left while it loaded stays away", !/Managed content/.test(text()) && /No shared folders yet/.test(text()), text());
  check("and leaves the header's button alone", root.querySelector(".cp-header-actions")?.textContent === "New shared folder", root.querySelector(".cp-header-actions")?.textContent);
  open("Storage");
  await settle(300);
  check("it opens when it is asked for", /Managed content/.test(text()), text());

  slow.set("/api/groups", 200);
  open("Users & Groups");
  await settle(100);
  const tab = (label: string) => [...root.querySelectorAll<HTMLButtonElement>(".cp-content .syn-tab")].find((b) => b.textContent === label)?.click();
  tab("Groups");
  await settle(20);
  tab("Users");
  await settle(300);
  check("Users and Groups do not mix either", /@budi/.test(text()) && !/Design/.test(text()), text());

  root.querySelector(".users-table tbody tr")?.dispatchEvent(new MouseEvent("dblclick", { bubbles: true }));
  await settle(100);
  const editor = dialogs()[0] ?? document.createElement("div");
  const name = editor.querySelector<HTMLInputElement>('[data-edit-field="display"]');
  check("an account opens in its editor", dialogs().length === 1 && name?.value === "Budi", dialogs().length);
  if (name) {
    name.value = "Budi S";
    name.dispatchEvent(new Event("input", { bubbles: true }));
  }
  failure = new ApiError(500, "internal", "the database is busy");
  button("Save changes", editor)?.click();
  await settle(60);
  check("a failed save says why and offers another try", /the database is busy/.test(editor.textContent ?? "") && Boolean(button("Try again", editor)), editor.textContent);
  failure = null;
  button("Try again", editor)?.click();
  await settle(60);
  check("a quota left alone is sent as it was", sent[0]?.body.quotaBytes === QUOTA && sent[0]?.body.displayName === "Budi S", JSON.stringify(sent));
  await settle(900);
  check("a saved editor closes", dialogs().length === 0, dialogs().length);

  tab("Groups");
  await settle(300);
  const row = root.querySelector<HTMLElement>(".cp-content tr.is-clickable");
  row?.click();
  row?.click();
  await settle(150);
  check("a double-click opens one group editor", dialogs().length === 1 && /Edit group/.test(dialogs()[0]?.textContent ?? ""), dialogs().length);
  finish();
}
void run();
