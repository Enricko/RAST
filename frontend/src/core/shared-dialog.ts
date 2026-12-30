// A dialog that every page of the account shows, in one line: the function
// that opens it, what it is about in words other pages understand, and how
// they find that again. See `AppContext.dialog`.

import type { AppContext } from "./app";
import { withSession, type DialogSession } from "./ui";

type Dialogs = Pick<AppContext, "dialog" | "onDialog">;

/**
 * Returns `open`, shared. A dialog about something says what (`say`, plain
 * JSON) and finds it again (`find`; nothing: it is gone, the dialog stays
 * closed). `open` may load something first: then it passes the session it is
 * given to `modal()` itself.
 */
export function sharedDialog(ctx: Dialogs, name: string, open: (about: undefined, session: DialogSession) => unknown): () => void;
export function sharedDialog<T>(ctx: Dialogs, name: string, open: (about: T, session: DialogSession) => unknown, say: (about: T) => unknown, find: (params: Record<string, unknown>) => T | undefined | Promise<T | undefined>): (about: T) => void;
export function sharedDialog<T>(
  ctx: Dialogs,
  name: string,
  open: (about: T, session: DialogSession) => unknown,
  say?: (about: T) => unknown,
  find?: (params: Record<string, unknown>) => T | undefined | Promise<T | undefined>,
): (about: T) => void {
  const show = (about: T): void => {
    const session = ctx.dialog(name, say?.(about));
    withSession(session, () => void open(about, session));
  };
  ctx.onDialog(name, async (params) => {
    if (!find) return show(undefined as T);
    const about = await find(params && typeof params === "object" ? (params as Record<string, unknown>) : {});
    if (about !== undefined) show(about);
  });
  return show;
}
