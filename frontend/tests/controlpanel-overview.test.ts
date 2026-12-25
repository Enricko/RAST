// Control Panel → All settings renders into the page host and replaces the
// "Loading…" line the Control Panel puts there first, so the top of the page
// does not keep loading. A small stand-in for the DOM is enough: the page
// only builds elements and appends them.
import assert from "node:assert/strict";
import test from "node:test";

class FakeNode {
  parent: FakeNode | null = null;
  children: FakeNode[] = [];
  className = "";
  textContent = "";
  readonly attributes = new Map<string, string>();
  readonly listeners = new Map<string, Array<(event: unknown) => void>>();
  readonly dataset: Record<string, string> = {};
  readonly classList = {
    add: (...names: string[]) => {
      this.className = [...new Set([...this.className.split(" ").filter(Boolean), ...names])].join(" ");
    },
  };
  hidden = false;
  tabIndex = 0;
  title = "";
  id = "";
  innerHTML = "";

  constructor(readonly tag: string) {}

  setAttribute(name: string, value: string): void {
    this.attributes.set(name, value);
  }

  getAttribute(name: string): string | null {
    return this.attributes.get(name) ?? null;
  }

  addEventListener(type: string, listener: (event: unknown) => void): void {
    this.listeners.set(type, [...(this.listeners.get(type) ?? []), listener]);
  }

  click(): void {
    for (const listener of this.listeners.get("click") ?? []) listener({});
  }

  appendChild(child: FakeNode): FakeNode {
    child.remove();
    child.parent = this;
    this.children.push(child);
    return child;
  }

  append(...children: FakeNode[]): void {
    for (const child of children) this.appendChild(child);
  }

  replaceChildren(...children: FakeNode[]): void {
    for (const child of this.children) child.parent = null;
    this.children = [];
    this.append(...children);
  }

  remove(): void {
    if (!this.parent) return;
    this.parent.children = this.parent.children.filter((child) => child !== this);
    this.parent = null;
  }

  /** Every element under this one whose class list holds `name`. */
  findAll(name: string): FakeNode[] {
    return this.children.flatMap((child) => [
      ...(child.className.split(" ").includes(name) ? [child] : []),
      ...child.findAll(name),
    ]);
  }

  text(): string {
    return this.textContent + this.children.map((child) => child.text()).join("");
  }
}

const fakeDocument = {
  createElement: (tag: string) => new FakeNode(tag),
  createElementNS: (_ns: string, tag: string) => new FakeNode(tag),
  createTextNode: (text: string) => Object.assign(new FakeNode("#text"), { textContent: text }),
};
const globals = globalThis as Record<string, unknown>;
globals.document = fakeDocument;
for (const name of [
  "HTMLInputElement",
  "HTMLButtonElement",
  "HTMLFormElement",
  "HTMLSelectElement",
  "HTMLTextAreaElement",
  "HTMLOptionElement",
  "HTMLAnchorElement",
  "HTMLTableCellElement",
]) {
  globals[name] ??= class {};
}

const { renderOverview } = await import("../src/apps/controlpanel/overview");
const { groupsFor, pagesFor } = await import("../src/apps/controlpanel/pages");

type Answers = Record<string, unknown>;

/** What the page asks and listens to: an API with these answers, no events. */
function fakeContext(answers: Answers): unknown {
  return {
    api: { get: (path: string) => (path in answers ? Promise.resolve(answers[path]) : Promise.reject(new Error("off"))) },
    events: { on: () => () => undefined, onResync: () => () => undefined, onStatus: () => () => undefined },
    store: { get: () => ({ user: { usedBytes: 99, quotaBytes: 100 } }) },
  };
}
globals.window = { setInterval: () => 0, clearInterval: () => undefined, setTimeout: () => 0, clearTimeout: () => undefined };

function render(isAdmin: boolean, answers: Answers = {}): { host: FakeNode; opened: string[]; stop: () => void } {
  const host = new FakeNode("div");
  host.appendChild(Object.assign(new FakeNode("div"), { className: "cp-loading", textContent: "Loading…" }));
  const opened: string[] = [];
  const stop = renderOverview(
    {
      host: host as unknown as HTMLElement,
      actions: new FakeNode("div") as unknown as HTMLElement,
      ctx: fakeContext(answers) as never,
      open: (tab, section) => opened.push(section ? `${tab}/${section}` : tab),
    },
    groupsFor(isAdmin),
    isAdmin,
  );
  return { host, opened, stop };
}

test("All settings replaces the loading line instead of adding below it", () => {
  const { host } = render(true);
  assert.equal(host.findAll("cp-loading").length, 0);
  assert.ok(!host.text().includes("Loading…"));
  assert.equal(host.children.length, 1);
  assert.equal(host.children[0]?.className, "cp-overview");
});

test("All settings shows a tile for every page the account may open", () => {
  for (const isAdmin of [true, false]) {
    const { host } = render(isAdmin);
    assert.equal(host.findAll("cp-overview-item").length, pagesFor(isAdmin).length);
    assert.equal(host.findAll("cp-overview-group").length, groupsFor(isAdmin).length);
  }
  assert.ok(!render(false).host.text().includes("Firewall"));
});

test("a tile opens its page", () => {
  const { host, opened } = render(true);
  host.findAll("cp-overview-item")[0]?.click();
  assert.deepEqual(opened, [groupsFor(true)[0]?.pages[0]?.id]);
});

test("what needs attention shows above the pages, and nothing when nothing does", async () => {
  const answered = () => new Promise((resolve) => setImmediate(resolve));
  const fine = render(true);
  await answered();
  assert.equal(fine.host.findAll("cp-overview-needs")[0]?.hidden, true);

  // An endpoint that fails leaves its part out; the rest still shows.
  const { host, opened } = render(true, {
    "/api/alerts": { active: [{ key: "cpu", title: "CPU is busy", severity: "warning" }] },
    "/api/security/certificates": { items: [{ host: "nas.home", status: "critical", daysLeft: 3 }] },
  });
  await answered();
  assert.equal(host.findAll("cp-overview-needs")[0]?.hidden, false);
  const rows = host.findAll("cp-need");
  assert.deepEqual(rows.map((row) => row.findAll("cp-need-title")[0]?.text()), [
    "The certificate of nas.home expires soon",
    "CPU is busy",
  ]);
  rows[0]?.click();
  rows[1]?.click();
  assert.deepEqual(opened, ["security/certificate", "alerts"]);

  // Other accounts hear about their own space, and ask for nothing.
  const own = render(false);
  await answered();
  assert.equal(own.host.findAll("cp-need").length, 1);
  assert.ok(own.host.text().includes("Your space is almost full"));
});

test("a page left before the answers came is not drawn into", async () => {
  const { host, stop } = render(true, { "/api/alerts": { active: [{ key: "cpu", title: "CPU", severity: "warning" }] } });
  stop();
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(host.findAll("cp-need").length, 0);
});
