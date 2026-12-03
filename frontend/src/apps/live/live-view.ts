// What a live window reads from its stream (see `index.ts`), checked before
// use: the stream is an app package's word.

/** A place to go from the live window: an app opened with its parameters. */
export interface LiveTarget {
  appId: string;
  params?: unknown;
  /** The button's words (for `open`). */
  label?: string;
}

/** How the work in the window stands. */
export interface LiveStatus {
  /** `working`: the app is being used now; `idle`: the window waits for more; `done`: the work ended; `closed`: the window is gone. */
  state: "working" | "idle" | "done" | "closed";
  /** One line about it ("RAST AI is typing in Report.docx"). */
  text: string;
  /** Who works in the window ("RAST AI"), for the title. */
  by: string;
  /** The chat (or other place) the work comes from. */
  chat: LiveTarget | null;
  /** Where to POST to stop the work (a path of the stream's own service). */
  stop: string | null;
  /** What the work made, to open in the person's own app. */
  open: LiveTarget | null;
  /** Where to POST the person's clicks and keys while the window is open (they edit in it too). */
  input: string | null;
}

/** A point the worker's pointer went to, in the picture's pixels. */
export interface LivePointer {
  x: number;
  y: number;
  action: "move" | "click" | "double" | "right" | "drag" | "scroll" | "type" | "key";
  toX?: number;
  toY?: number;
}

const STATES = new Set(["working", "idle", "done", "closed"]);
const ACTIONS = new Set(["move", "click", "double", "right", "drag", "scroll", "type", "key"]);
const PLAIN_ID = /^[A-Za-z0-9_-]{1,64}$/;

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

/** The stream's service: its first two path segments (`/api/ai/`). */
export function serviceOf(source: string): string | null {
  const match = /^(\/[A-Za-z0-9_-]+\/[A-Za-z0-9_-]+\/)/.exec(source);
  return match?.[1] ?? null;
}

/** A plain path of the stream's own service (`/api/ai/…`), null for anything else. */
export function ownPath(path: unknown, source: string): string | null {
  const service = serviceOf(source);
  if (!service || typeof path !== "string" || path.length > 512) return null;
  if (!path.startsWith(service) || path.includes("//") || !/^[A-Za-z0-9_./~%-]+$/.test(path)) return null;
  if (path.split("/").some((part) => part === "." || part === "..")) return null;
  return path;
}

/** The stream address the window was given (a plain path below `/api/`). */
export function sourceOf(params: unknown): string | null {
  if (!isRecord(params) || typeof params.source !== "string") return null;
  const source = params.source;
  return source.startsWith("/api/") && serviceOf(source) && ownPath(source, source) ? source : null;
}

function target(value: unknown): LiveTarget | null {
  if (!isRecord(value) || typeof value.appId !== "string" || !PLAIN_ID.test(value.appId)) return null;
  let params: unknown;
  try {
    params = value.params === undefined ? undefined : JSON.parse(JSON.stringify(value.params));
  } catch {
    return null;
  }
  if (params !== undefined && JSON.stringify(params).length > 4096) return null;
  const label = typeof value.label === "string" ? value.label.trim().slice(0, 60) : "";
  return { appId: value.appId, ...(params === undefined ? {} : { params }), ...(label ? { label } : {}) };
}

/** The status event's data, checked. */
export function readStatus(data: unknown, source: string): LiveStatus | null {
  if (!isRecord(data) || typeof data.state !== "string" || !STATES.has(data.state)) return null;
  const text = typeof data.text === "string" ? data.text.trim().slice(0, 200) : "";
  const by = typeof data.by === "string" ? data.by.trim().slice(0, 40) : "";
  return {
    state: data.state as LiveStatus["state"],
    text,
    by,
    chat: target(data.chat),
    stop: ownPath(data.stop, source),
    open: target(data.open),
    input: data.state === "closed" ? null : ownPath(data.input, source),
  };
}

const coordinate = (value: unknown): value is number => typeof value === "number" && Number.isFinite(value) && Math.abs(value) <= 100_000;

/** The pointer event's data, checked. */
export function readPointer(data: unknown): LivePointer | null {
  if (!isRecord(data) || !coordinate(data.x) || !coordinate(data.y)) return null;
  if (typeof data.action !== "string" || !ACTIONS.has(data.action)) return null;
  const pointer: LivePointer = { x: data.x, y: data.y, action: data.action as LivePointer["action"] };
  if (coordinate(data.toX) && coordinate(data.toY)) {
    pointer.toX = data.toX;
    pointer.toY = data.toY;
  }
  return pointer;
}

/** The frame event's data: a JPEG picture (base64) and its size. */
export function readFrame(data: unknown): { jpeg: string; w: number; h: number } | null {
  if (!isRecord(data) || typeof data.jpeg !== "string" || data.jpeg.length > 8 * 1024 * 1024) return null;
  if (!/^[A-Za-z0-9+/]+={0,2}$/.test(data.jpeg)) return null;
  const w = typeof data.w === "number" && data.w > 0 && data.w <= 8192 ? data.w : 0;
  const h = typeof data.h === "number" && data.h > 0 && data.h <= 8192 ? data.h : 0;
  if (!w || !h) return null;
  return { jpeg: data.jpeg, w, h };
}

/** Where a picture of `w`×`h` shows in a box (scaled to fit, centred). */
export function fitRect(boxW: number, boxH: number, w: number, h: number): { x: number; y: number; w: number; h: number } {
  if (boxW <= 0 || boxH <= 0 || w <= 0 || h <= 0) return { x: 0, y: 0, w: 0, h: 0 };
  const scale = Math.min(boxW / w, boxH / h);
  const fw = w * scale;
  const fh = h * scale;
  return { x: (boxW - fw) / 2, y: (boxH - fh) / 2, w: fw, h: fh };
}
