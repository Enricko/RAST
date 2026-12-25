// Links to websites open in RAST's own web browser when the account has one:
// an app whose window `opens` addresses (RAST Browser). Otherwise they open
// as they are, in a new tab of the browser that RAST is open in.
//
// The desktop does this for all its windows at once, package apps too: for
// links, for `window.open(address, "_blank", "noopener")`, and for both in
// frames of RAST's own address (VS Code, phpMyAdmin, mail messages).
//
// The person's own browser keeps
// * RAST's own addresses (a download, a preview): the sign-in is there;
// * a click with a modifier key or another button, as in any browser;
// * a link marked `data-browser="own"`;
// * pages to sign in and of the person's accounts (`account-pages.ts`): that
//   is where they are signed in;
// * addresses of the network the device is in, which the server opens for
//   nobody.

import { isAccountPage } from "./account-pages";
import type { AppContext, AppDefinition } from "./app";

/** What a window may say it `opens`, beside files: websites, and programs on this server (administrators). */
export type AddressKind = "web" | "localhost";

export const isAddressKind = (rule: string): rule is AddressKind => rule === "web" || rule === "localhost";

/** The mark of a link that stays with the person's own browser. */
const OWN = '[data-browser="own"]';

/**
 * RAST AI shows what a link in a chat leads to in a panel beside it, a web
 * page as a card with a button. A browser shows the page itself; documents,
 * which the panel turns into pages, stay there.
 */
const CHAT_LINK = "a[data-view-url]";
const DOCUMENT = /\.(pdf|docx?|xlsx?|pptx?|od[tsp]|rtf)$/i;

export interface Address {
  url: string;
  kind: AddressKind;
}

/** Where a link leads, for RAST's web browser; null for what the person's own browser keeps. */
export function addressOf(href: string, base: string, rast: string): Address | null {
  let url: URL;
  try {
    url = new URL(href, base);
  } catch {
    return null;
  }
  if (!/^https?:$/.test(url.protocol) || url.origin === rast || url.username || url.password) return null;
  const host = url.hostname.replace(/\.$/, "");
  // Programs that listen everywhere say so in place of an address.
  if (host === "0.0.0.0" || host === "[::]") url.hostname = "localhost";
  else if (!/(^|\.)localhost$|^127\.0\.0\.1$|^\[::1\]$/.test(host)) return isNear(host) || isAccountPage(url) ? null : { url: url.href, kind: "web" };
  return { url: url.href, kind: "localhost" };
}

/** An address or a name of a private network. */
function isNear(host: string): boolean {
  if (host.startsWith("[")) return /^\[(f[cd]|fe[89ab])/.test(host);
  const [, a, b] = /^(\d+)\.(\d+)\.\d+\.\d+$/.exec(host)?.map(Number) ?? [];
  if (a !== undefined && b !== undefined) {
    return a === 10 || a === 127 || (a === 192 && b === 168) || (a === 169 && b === 254) || (a === 172 && b >> 4 === 1) || (a === 100 && b >> 6 === 1);
  }
  return !host.includes(".") || /\.(local|lan|home|internal|home\.arpa)$/.test(host);
}

/** The app that opens addresses of a kind for this account, of those it may open. */
export function browserFor(apps: AppDefinition[], kind: AddressKind, admin: boolean): AppDefinition | undefined {
  if (kind === "localhost" && !admin) return undefined;
  return apps.find((app) => app.opens?.includes(kind));
}

/** Whether programs on this server's localhost open in RAST's web browser for the account. */
export function opensLocalhost(ctx: Pick<AppContext, "desktop" | "store">): boolean {
  return browserFor(ctx.desktop.apps(), "localhost", ctx.store.isAdmin()) !== undefined;
}

/** Open an address as a click on a link does, or in the person's own browser (`own`). */
export function openAddress(url: string, own = false): void {
  const link = document.createElement("a");
  link.href = url;
  link.target = "_blank";
  link.rel = "noopener noreferrer";
  if (own) link.dataset.browser = "own";
  document.body.append(link);
  link.click();
  link.remove();
}

/**
 * Follow the links of the desktop's page and of the frames in it. `open`
 * shows an address in RAST's web browser, or says that there is none for it.
 * Returns the function that stops it.
 */
export function followLinks(page: Window & typeof globalThis, open: (address: Address) => boolean): () => void {
  const over = new AbortController();
  const rast = page.location.origin;
  const known = new WeakSet<Document>();

  const show = (href: string, base: string): boolean => {
    const address = addressOf(href, base, rast);
    return address !== null && open(address);
  };
  const isForAccount = (href: string, base: string): boolean => /^https?:/i.test(href) && URL.canParse(href, base) && isAccountPage(new URL(href, base));

  // (A frame goes with what follows it: held on to from here, a closed VS Code
  // would stay in memory for as long as the desktop is open.)
  const follow = (win: Window & typeof globalThis, signal?: AbortSignal): void => {
    known.add(win.document);
    const native = win.open;
    let ends = new AbortController();
    win.addEventListener(
      "click",
      (event) => {
        ends.abort();
        if (event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
        const link = event.composedPath().find((node) => /^(a|area)$/.test((node as Element).localName ?? "")) as Element | undefined;
        const href = link?.getAttribute("href");
        if (!link || !href || link.hasAttribute("download") || link.closest(OWN)) return;
        if (link.matches(CHAT_LINK) && !DOCUMENT.test(href.replace(/[?#].*/, ""))) {
          // (Its panel shows nobody signed in.)
          if (isForAccount(href, link.baseURI)) native.call(win, href, "_blank", "noopener,noreferrer");
          else if (!show(href, link.baseURI)) return;
          event.preventDefault();
          event.stopPropagation();
          return;
        }
        // An app goes first: when it takes the click for itself, it prevents
        // the browser's way. So this looks where the click ends, at the
        // window or where an app stopped it.
        ends = new AbortController();
        const end = (now: Event): void => {
          if (now !== event || (now.currentTarget !== win && !now.cancelBubble)) return;
          ends.abort();
          if (!now.defaultPrevented && show(href, link.baseURI)) now.preventDefault();
        };
        for (const node of event.composedPath()) node.addEventListener("click", end, { signal: ends.signal });
      },
      { capture: true, signal },
    );

    win.open = (address, target, features) => {
      // Whoever asks for no opener gets no window back either way. Without
      // the person's click the browser answers, as it does for any page.
      const alone = /\b(noopener|noreferrer)\b/i.test(features ?? "");
      if (alone && address && win.navigator.userActivation?.isActive !== false && show(String(address), win.document.baseURI)) return null;
      return native.call(win, address, target, features);
    };
    signal?.addEventListener("abort", () => (win.open = native));

    // Each page that a frame loads, when it is one of RAST's address.
    win.document.addEventListener(
      "load",
      ({ target }) => {
        const frame = target as HTMLIFrameElement;
        if (frame.localName !== "iframe" || !frame.contentDocument || known.has(frame.contentDocument)) return;
        follow(frame.contentWindow as Window & typeof globalThis);
      },
      { capture: true, signal },
    );
  };

  follow(page, over.signal);
  return () => over.abort();
}
