// Links, clicked in a real page: what goes to RAST's web browser, what an app
// keeps for itself, and what stays with the person's own browser.

import { followLinks, openAddress } from "../../src/core/links";
import { check, finish } from "./harness";

const SITE = "https://example.org/page";
let there = true;
const opened: string[] = [];
const took = (): string => opened.splice(0).join(" ");
const native: unknown[][] = [];
window.open = (...asked: unknown[]) => (native.push(asked), null);
// (Nobody clicks here: scripts say what a person would do.)
Object.defineProperty(navigator, "userActivation", { value: { isActive: true }, configurable: true });

const stop = followLinks(window, ({ url, kind }) => {
  if (there) opened.push(`${kind}:${url}`);
  return there;
});

const link = (href: string, change: (link: HTMLAnchorElement) => void = () => {}, within: ParentNode & Node = document.body): HTMLAnchorElement => {
  const made = within.ownerDocument!.createElement("a");
  made.href = href;
  made.target = "_blank";
  made.rel = "noopener noreferrer";
  made.innerHTML = "<b>link</b>";
  change(made);
  within.append(made);
  return made;
};
/** Click a link's text; true when the browser's own way is left to it. */
const click = (el: Element, how: MouseEventInit = {}): boolean =>
  (el.querySelector("b") ?? el).dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true, composed: true, button: 0, ...how }));
const row = (stops: (event: Event) => void): HTMLElement => {
  const made = document.createElement("div");
  made.addEventListener("click", stops);
  document.body.append(made);
  return made;
};

async function run(): Promise<void> {
  check("a link to a website goes to RAST's browser", !click(link(SITE)) && took() === `web:${SITE}`);
  check("so does one of a program on this server", !click(link("http://localhost:3000/")) && took() === "localhost:http://localhost:3000/");
  check("a link without target does not take the desktop away", !click(link(SITE, (a) => a.removeAttribute("target"))) && took() === `web:${SITE}`);

  // Apps.
  check("an app that takes the click keeps it", !click(link(SITE, (a) => a.addEventListener("click", (event) => event.preventDefault()))) && took() === "");
  check("also in a handler further out", !click(link(SITE, undefined, row((event) => event.preventDefault()))) && took() === "");
  check("a link that hides its click from its row still opens", !click(link(SITE, (a) => a.addEventListener("click", (event) => event.stopPropagation()))) && took() === `web:${SITE}`);
  check("so does one in a panel that stops clicks", !click(link(SITE, undefined, row((event) => event.stopPropagation()))) && took() === `web:${SITE}`);
  const both = (event: Event): void => (event.stopPropagation(), event.preventDefault());
  check("a click taken and stopped is the app's", !click(link(SITE, undefined, row(both))) && took() === "");
  const last = link(SITE, (a) => a.addEventListener("click", (event) => event.stopImmediatePropagation()));
  check("one that nobody else may see is left to the browser", click(last) && took() === "");
  check("and leaves nothing behind", !click(link("https://example.org/next")) && took() === "web:https://example.org/next");

  // RAST AI's chats: a page in the browser, a document in the panel beside the chat.
  let panel = 0;
  const chat = row((event) => (event.preventDefault(), (panel += 1)));
  const said = (href: string): HTMLAnchorElement => link(href, (a) => (a.dataset.viewUrl = href), chat);
  check("a page in a chat opens in the browser", !click(said(SITE)) && took() === `web:${SITE}` && panel === 0);
  check("a document opens beside the chat", !click(said("https://example.org/a.pdf?x=1")) && took() === "" && panel === 1);

  const key = "https://github.com/login/device";
  check("a page to sign in, in a chat, opens in the person's own browser", !click(said(key)) && took() === "" && panel === 1 && native.splice(0).join() === `${key},_blank,noopener,noreferrer`);

  // The person's own browser.
  check("a page to sign in is the browser's", click(link(key)) && took() === "");
  check("also in a new tab", (window.open(key, "_blank", "noopener,noreferrer"), took()) === "" && native.splice(0).length === 1);
  for (const how of [{ metaKey: true }, { ctrlKey: true }, { shiftKey: true }, { altKey: true }, { button: 1 }]) {
    check(`a click with ${JSON.stringify(how)} is the browser's`, click(link(SITE), how) && took() === "");
  }
  check("a marked link is, too", click(link(SITE, (a) => (a.dataset.browser = "own"))) && took() === "");
  check("and a download", click(link(SITE, (a) => (a.download = "x"))) && took() === "");
  check("and RAST's own pages", click(link("#top", (a) => a.removeAttribute("target"))) && took() === "");
  openAddress(SITE);
  check("an address is opened like a link", took() === `web:${SITE}`);
  openAddress(SITE, true);
  check("or in the person's own browser", took() === "");
  there = false;
  check("without a browser in RAST every link is as before", click(link(SITE)) && took() === "");
  window.open(SITE, "_blank", "noopener");
  check("and every new tab", took() === "" && native.splice(0).length === 1);
  there = true;

  // window.open.
  check("a new tab for a website goes to RAST's browser", window.open(SITE, "_blank", "noopener,noreferrer") === null && took() === `web:${SITE}` && native.length === 0);
  window.open(SITE, "_blank");
  check("a window that an app keeps hold of is a real one", took() === "" && native.splice(0).length === 1);
  window.open("/api/files/raw", "_blank", "noopener");
  check("RAST's own pages open as tabs", took() === "" && native.splice(0).length === 1);
  Object.defineProperty(navigator, "userActivation", { value: { isActive: false }, configurable: true });
  window.open(SITE, "_blank", "noopener");
  check("nothing opens by itself", took() === "" && native.splice(0).length === 1);
  Object.defineProperty(navigator, "userActivation", { value: { isActive: true }, configurable: true });

  // Frames of RAST's own address: VS Code; a mail message, which runs no scripts.
  const frame = async (sandbox: string | null, inner: string): Promise<HTMLIFrameElement> => {
    const made = document.createElement("iframe");
    if (sandbox !== null) made.setAttribute("sandbox", sandbox);
    made.srcdoc = inner;
    const loaded = new Promise((resolve) => made.addEventListener("load", resolve, { once: true }));
    document.body.append(made);
    await loaded;
    return made;
  };
  const code = await frame(null, "<p>code</p>");
  check("a link in a frame", !click(link(SITE, undefined, code.contentDocument!.body)) && took() === `web:${SITE}`);
  Object.defineProperty(code.contentWindow!.navigator, "userActivation", { value: { isActive: true } });
  check("a new tab from a frame", code.contentWindow!.open(SITE, "_blank", "noopener") === null && took() === `web:${SITE}`);
  const mail = await frame("allow-same-origin allow-popups allow-popups-to-escape-sandbox", `<base target="_blank"><a href="${SITE}"><b>x</b></a>`);
  check("a link in a mail message", !click(mail.contentDocument!.querySelector("a")!) && took() === `web:${SITE}`);
  const again = new Promise((resolve) => mail.addEventListener("load", resolve, { once: true }));
  mail.srcdoc = `<a href="${SITE}2" target="_blank"><b>y</b></a>`;
  await again;
  check("also after the frame loaded another page", !click(mail.contentDocument!.querySelector("a")!) && took() === `web:${SITE}2`);

  stop();
  const [open] = [window.open];
  open(SITE, "_blank", "noopener");
  check("signed out, links are the browser's again", click(link(SITE)) && took() === "" && native.splice(0).length === 1);
}

void run()
  .catch((error: unknown) => check("ran", false, error))
  .then(finish);
