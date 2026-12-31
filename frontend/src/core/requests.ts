// Counts the requests of this page that change something. A person's click
// that sends one did something; one that does not only changed what they see
// (shell/window-view.ts shows that on the account's other pages, too).

/** What the desktop saves of what is seen: no change of anything else. */
const OWN = /^\/api\/(desktop|prefs|events)\b/;

let sent = 0;
/** Whether a changing request to a path is refused right now. */
const holds = new Set<(path: string) => boolean>();
const listeners = new Set<() => void>();

/** Somebody else than the person makes this page send changes (shell/hand). */
export interface ChangeMaker {
  /** What they did, for the server (null: nothing now). */
  by(): string | null;
  sent(answer: Promise<unknown>): void;
}
let maker: ChangeMaker | null = null;
const MARK = "X-RAST-Hand";
/** (The person's answers to the account's questions are never somebody else's.) */
const ANSWERS = /^\/api\/cli\b/;

export function changedBy(somebody: ChangeMaker): () => void {
  maker = somebody;
  return () => {
    if (maker === somebody) maker = null;
  };
}

/** What a change to `address` says about who made it. */
export function madeBy(address: string): Record<string, string> {
  const what = ANSWERS.test(pathOf(address)) ? null : (maker?.by() ?? null);
  return what === null ? {} : { [MARK]: what };
}

/** Requests that change something, sent by this page so far. */
export const changesSent = (): number => sent;

/** `heard` runs with each of them; returns what ends it. */
export function onChangeSent(heard: () => void): () => void {
  listeners.add(heard);
  return () => void listeners.delete(heard);
}

/** A request is refused while `refuses` says so for its path; returns what ends that. */
export function holdChanges(refuses: (path: string) => boolean): () => void {
  holds.add(refuses);
  return () => void holds.delete(refuses);
}

export const refusal = (): Error => new TypeError("This screen shows what another one opened.");

const pathOf = (address: string): string => {
  try {
    return new URL(address, "http://here").pathname;
  } catch {
    return address;
  }
};

/** Something is sent that changes something, by another way than `fetch`. */
export function changeSent(): void {
  sent += 1;
  for (const heard of [...listeners]) heard();
}

export function isChange(method: string | undefined, address: string): boolean {
  if (/^(GET|HEAD|OPTIONS)?$/i.test(method ?? "")) return false;
  return !OWN.test(pathOf(address));
}

/** Count from now on, whoever sends them (an app package has requests of its own). */
export function countChanges(target: Window & typeof globalThis = window): void {
  const send = target.fetch;
  target.fetch = function counted(this: unknown, input: RequestInfo | URL, init?: RequestInit): Promise<Response> {
    const request = typeof Request !== "undefined" && input instanceof Request ? input : null;
    if (isChange(init?.method ?? request?.method, request?.url ?? String(input))) {
      const path = pathOf(request?.url ?? String(input));
      if ([...holds].some((refuses) => refuses(path))) return Promise.reject(refusal());
      changeSent();
      const mark = madeBy(request?.url ?? String(input));
      if (mark[MARK] !== undefined) {
        const headers = new Headers(init?.headers ?? request?.headers);
        headers.set(MARK, mark[MARK]);
        const answer = send.call(target, input, { ...init, headers });
        maker?.sent(answer);
        return answer;
      }
    }
    return send.call(target, input, init);
  };
}
