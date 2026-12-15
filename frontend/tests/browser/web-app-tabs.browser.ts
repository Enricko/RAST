// A tab that another app adds to a web app's page, in a real browser: its
// module fills it and learns which web app it is on, a tab that cannot open
// says so and opens again, and what the module leaves is cleaned up when the
// tab closes, also when it closes before the module answered.
import { addedTab, isTab } from "../../src/apps/studio/app";
import type { WebAppTabContext, WebAppTabDefinition, WebAppTabInstance } from "../../src/core/web-app-tabs";
import { check, finish } from "./harness";

const opened: Array<[string, unknown]> = [];
const studio = {
  ctx: { api: {}, toast: {}, openApp: (id: string, params?: unknown) => opened.push([id, params]) },
  find: (id: string) => (id === "web-1" ? { name: "shop" } : undefined),
} as unknown as Parameters<typeof addedTab>[0];

const settle = (ms = 30) => new Promise((resolve) => setTimeout(resolve, ms));

function definition(mount: (ctx: WebAppTabContext) => WebAppTabInstance | void | Promise<WebAppTabInstance | void>): WebAppTabDefinition {
  return { id: "pro:pro", appId: "pro", title: "Pro", mount };
}

async function run(): Promise<void> {
  // The module fills the tab, and is told which web app it is on.
  let seen: WebAppTabContext | null = null;
  let destroyed = 0;
  let cleaned = 0;
  const page = addedTab(
    studio,
    "web-1",
    definition((ctx) => {
      seen = ctx;
      ctx.root.append(Object.assign(document.createElement("p"), { textContent: `Pro for ${ctx.webApp.name}` }));
      ctx.onDispose(() => cleaned++);
      return { destroy: () => destroyed++ };
    }),
  );
  document.body.append(page.el);
  check("the tab says it is opening", page.el.textContent === "Opening Pro…", page.el.textContent);
  await settle();
  const ctx = seen as WebAppTabContext | null;
  check("the module gets the web app", ctx?.webApp.id === "web-1" && ctx.webApp.name === "shop", JSON.stringify(ctx?.webApp));
  check("what the module drew shows", page.el.querySelector(".st-added")?.textContent === "Pro for shop", page.el.innerHTML);
  ctx?.openApp("pro", { tab: "licenses" });
  check("the module opens other apps", JSON.stringify(opened) === JSON.stringify([["pro", { tab: "licenses" }]]), JSON.stringify(opened));
  page.dispose?.();
  check("closing destroys the module's tab once", destroyed === 1 && cleaned === 1, `${destroyed} ${cleaned}`);
  let late = 0;
  ctx?.onDispose(() => late++);
  check("something left to do after it closed is done at once", late === 1, late);
  page.el.remove();

  // A module that fails says so, and Try again opens it again.
  let tries = 0;
  const failing = addedTab(
    studio,
    "web-1",
    definition((one) => {
      tries++;
      if (tries === 1) {
        one.onDispose(() => cleaned++);
        throw new Error("The window module answered 404");
      }
      one.root.textContent = "second try";
    }),
  );
  document.body.append(failing.el);
  await settle();
  const alert = failing.el.querySelector('[role="alert"]');
  check("a tab that cannot open says why", Boolean(alert?.textContent?.includes("Pro could not open.") && alert.textContent.includes("404")), failing.el.textContent);
  check("what the failed try left is cleaned up", cleaned === 2, cleaned);
  failing.el.querySelector<HTMLButtonElement>("button")?.click();
  await settle();
  check("Try again opens it again", tries === 2 && failing.el.textContent === "second try", failing.el.textContent);
  failing.dispose?.();
  failing.el.remove();

  // Closed before the module answered: what it gives back is destroyed.
  let answer: (instance: WebAppTabInstance) => void = () => {};
  let lateDestroyed = 0;
  const slow = addedTab(
    studio,
    "web-2",
    definition((one) => {
      check("an app the page does not know has no name", one.webApp.id === "web-2" && one.webApp.name === "", JSON.stringify(one.webApp));
      return new Promise<WebAppTabInstance>((resolve) => (answer = resolve));
    }),
  );
  await settle();
  slow.dispose?.();
  answer({ destroy: () => lateDestroyed++ });
  await settle();
  check("a tab closed while opening destroys what comes after", lateDestroyed === 1 && slow.el.textContent === "Opening Pro…", `${lateDestroyed} ${slow.el.textContent}`);

  // Which tabs a place may name.
  const added = [definition(() => undefined)];
  check("Web Apps' own tabs are tabs", isTab("overview") && isTab("settings", added));
  check("an added tab is one while its app adds it", isTab("pro:pro", added) && !isTab("pro:pro") && !isTab("pro:other", added));
  check("other words are not tabs", !isTab("nope", added) && !isTab(undefined, added) && !isTab(7));
}

run()
  .catch((error) => check("the run finished", false, error instanceof Error ? error.stack : error))
  .finally(finish);
