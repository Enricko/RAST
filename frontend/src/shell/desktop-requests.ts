// RAST AI working in the person's own app windows (RAST host API 10): an
// app package's request reaches the account's open desktop pages as the
// `desktop.request` event `{id, app, page}`; this page takes it (the first
// page to claim it; only the page named, when it names one), hands it to
// its window of the app (`DesktopActions.request`) and posts the window's
// answer. `rast.batch` runs several methods in that window in order: an
// optional `before`, then `calls` up to the first that fails (or whose
// condition, `when`, an earlier call's answer does not meet), then an
// optional `after` whatever happened.

import type { ApiClient } from "../core/api";
import { codeOf } from "../core/coded-error";
import { errorMessage } from "../core/ui";
import { PAGE_ID } from "../core/page-id";

/** The event's data. */
export interface DesktopRequestEvent {
  id?: unknown;
  app?: unknown;
  page?: unknown;
}

/** What the page gets when it takes a request. */
export interface ClaimedRequest {
  app: string;
  method: string;
  params: unknown;
  window: string | null;
  /** An AI program of the account's own workspace asks: its name. */
  hand?: string | null;
}

/** One method of a batch. */
export interface BatchStep {
  method: string;
  params?: unknown;
  /** Run it only when an earlier call of the batch answered so. */
  when?: StepCondition;
}

/** `call`'s answer (an index into the batch's calls) has `equals` at `path` (`undo.0`). */
export interface StepCondition {
  call: number;
  path: string;
  equals: string | number | boolean | null;
}

/** One method's outcome in a batch's answer. */
export interface StepOutcome {
  ok: boolean;
  result?: unknown;
  error?: string;
  code?: string;
}

/** The app's window answered (`window`: its key in the desktop session). */
export interface WindowAnswer {
  result: unknown;
  window: string | null;
}

/** Hand one method to the account's window of `app` (`window`: only that one). */
export type WindowRequest = (app: string, method: string, params: unknown, window: string | null) => Promise<WindowAnswer>;

/** What the account's own workspace asks: of the desktop, or of a window with the hand's name on it. */
export type HandRequest = (claimed: ClaimedRequest, request: WindowRequest) => Promise<WindowAnswer>;

/** Methods of one batch at most. */
export const MAX_BATCH_CALLS = 60;
/** A hidden page waits this long before it takes a request: a page in view goes first. */
export const HIDDEN_DELAY_MS = 600;

export { CodedError, codeOf } from "../core/coded-error";

const METHOD = /^[A-Za-z0-9._-]{3,64}$/;
const PATH = /^[A-Za-z0-9_-]{1,64}(\.[A-Za-z0-9_-]{1,64}){0,7}$/;

/** A step as the batch gives it, or null for one that is not a method. */
export function readStep(value: unknown): BatchStep | null {
  if (!value || typeof value !== "object") return null;
  const { method, params, when } = value as { method?: unknown; params?: unknown; when?: unknown };
  if (typeof method !== "string" || !METHOD.test(method) || !method.includes(".") || method === "rast.batch") return null;
  const step: BatchStep = { method, params: params && typeof params === "object" ? params : {} };
  if (when !== undefined) {
    const condition = readCondition(when);
    if (!condition) return null;
    step.when = condition;
  }
  return step;
}

function readCondition(value: unknown): StepCondition | null {
  if (!value || typeof value !== "object") return null;
  const { call, path, equals } = value as { call?: unknown; path?: unknown; equals?: unknown };
  if (typeof call !== "number" || !Number.isInteger(call) || call < 0 || call >= MAX_BATCH_CALLS) return null;
  if (typeof path !== "string" || !PATH.test(path)) return null;
  const plain = equals === null || ["string", "number", "boolean"].includes(typeof equals);
  return plain ? { call, path, equals: equals as StepCondition["equals"] } : null;
}

/** Whether a batch's answers so far meet a step's condition. */
export function conditionMet(condition: StepCondition, done: StepOutcome[]): boolean {
  const outcome = done[condition.call];
  if (!outcome || !outcome.ok) return false;
  let value: unknown = outcome.result;
  for (const part of condition.path.split(".")) {
    if (value === null || typeof value !== "object") return false;
    value = Array.isArray(value) ? (/^\d+$/.test(part) ? value[Number(part)] : undefined) : (value as Record<string, unknown>)[part];
  }
  return value === condition.equals;
}

/**
 * Run one request: a single method, or `rast.batch` (`{before?, calls,
 * after?}` → `{before?, batch: [outcome], after?}`). A batch follows the
 * window the first step answered in.
 */
export async function runRequest(request: WindowRequest, claimed: ClaimedRequest): Promise<WindowAnswer> {
  if (claimed.method !== "rast.batch") return request(claimed.app, claimed.method, claimed.params ?? {}, claimed.window);
  const params = (claimed.params ?? {}) as { before?: unknown; calls?: unknown; after?: unknown };
  const calls = Array.isArray(params.calls) ? params.calls : [];
  if (calls.length > MAX_BATCH_CALLS) throw new Error(`a batch runs at most ${MAX_BATCH_CALLS} methods`);
  const steps = calls.map(readStep);
  if (steps.some((step) => step === null)) throw new Error("each call of a batch is {method, params}");
  let window = claimed.window;
  const one = async (step: BatchStep): Promise<StepOutcome> => {
    try {
      const answer = await request(claimed.app, step.method, step.params ?? {}, window);
      window = answer.window ?? window;
      return { ok: true, result: answer.result ?? null };
    } catch (error) {
      const code = codeOf(error);
      return { ok: false, error: errorMessage(error), ...(code ? { code } : {}) };
    }
  };
  const result: { before?: StepOutcome; batch: StepOutcome[]; after?: StepOutcome } = { batch: [] };
  const before = params.before === undefined ? null : readStep(params.before);
  if (before) result.before = await one(before);
  if (!result.before || result.before.ok) {
    for (const step of steps) {
      if (!step) break;
      if (step.when && !conditionMet(step.when, result.batch)) {
        result.batch.push({ ok: false, error: "its condition (when) was not met", code: "skipped" });
        break;
      }
      const outcome = await one(step);
      result.batch.push(outcome);
      if (!outcome.ok) break;
    }
  }
  const after = params.after === undefined ? null : readStep(params.after);
  if (after) result.after = await one(after);
  return { result, window };
}

/** Take a request RAST handed the account's pages, and answer it. */
export async function takeRequest(
  api: Pick<ApiClient, "post">,
  request: WindowRequest,
  event: DesktopRequestEvent,
  hidden: () => boolean,
  hand?: HandRequest,
): Promise<void> {
  const id = typeof event.id === "string" ? event.id : "";
  if (!id) return;
  if (typeof event.page === "string" && event.page !== PAGE_ID) return;
  // Another page in view takes it first.
  if (typeof event.page !== "string" && hidden()) await new Promise((resolve) => setTimeout(resolve, HIDDEN_DELAY_MS));
  const path = `/api/desktop/requests/${encodeURIComponent(id)}`;
  let claimed: ClaimedRequest;
  try {
    claimed = await api.post<ClaimedRequest>(`${path}/claim`, { page: PAGE_ID });
  } catch {
    // Another page took it, or it no longer waits.
    return;
  }
  let body: Record<string, unknown>;
  try {
    const answer = await (claimed.hand && hand ? hand(claimed, request) : runRequest(request, claimed));
    body = { page: PAGE_ID, ok: true, result: answer.result ?? null, ...(answer.window ? { window: answer.window } : {}) };
  } catch (error) {
    const code = codeOf(error);
    body = { page: PAGE_ID, ok: false, error: errorMessage(error), ...(code ? { code } : {}) };
  }
  try {
    await api.post(`${path}/answer`, body);
  } catch {
    // The package stopped waiting.
  }
}
