// Counts the requests of this page that change something. A person's click
// that sends one did something; one that does not only changed what they see
// (shell/window-view.ts shows that on the account's other pages, too).

/** What the desktop saves of what is seen: no change of anything else. */
const OWN = /^\/api\/(desktop|prefs|events)\b/;

let sent = 0;
let held = false;
const listeners = new Set<() => void>();

/** Requests that change something, sent by this page so far. */
export const changesSent = (): number => sent;

/** `heard` runs with each of them; returns what ends it. */
export function onChangeSent(heard: () => void): () => void {
  listeners.add(heard);
  return () => void listeners.delete(heard);
}

/**
 * Run `show`, which only shows something: a request of its own that would
 * change something is refused.
 */
export function withoutChanges(show: () => void): void {
  held = true;
  try {
    show();
  } finally {
    held = false;
  }
}

export function isChange(method: string | undefined, address: string): boolean {
  if (/^(GET|HEAD|OPTIONS)?$/i.test(method ?? "")) return false;
  let path = address;
  try {
    path = new URL(address, "http://here").pathname;
  } catch {
    /* it is counted as it is */
  }
  return !OWN.test(path);
}

/** Count from now on, whoever sends them (an app package has requests of its own). */
export function countChanges(target: Window & typeof globalThis = window): void {
  const send = target.fetch;
  target.fetch = function counted(this: unknown, input: RequestInfo | URL, init?: RequestInit): Promise<Response> {
    const request = typeof Request !== "undefined" && input instanceof Request ? input : null;
    if (isChange(init?.method ?? request?.method, request?.url ?? String(input))) {
      if (held) return Promise.reject(new TypeError("this page only shows what another one opened"));
      sent += 1;
      for (const heard of [...listeners]) heard();
    }
    return send.call(target, input, init);
  };
}
