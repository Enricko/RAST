// Pure parts of the start menu's layout: who is signed in (the account button
// in the fixed footer) and the footer's action buttons. Kept free of the DOM
// so the tests can check them.

export type StartActionId = "personalize" | "display" | "shortcuts" | "about" | "signout";

export interface StartAction {
  id: StartActionId;
  label: string;
  icon: string;
  danger?: boolean;
}

/**
 * The footer's buttons, right of the account button, in order. Sign out comes
 * last, like the power button in Windows. The footer never scrolls, so every
 * one of them stays in view however many apps the menu lists.
 */
export const START_ACTIONS: readonly StartAction[] = [
  { id: "personalize", label: "Personalize", icon: "wallpaper" },
  { id: "display", label: "Display settings", icon: "monitor" },
  { id: "shortcuts", label: "Keyboard shortcuts", icon: "grid" },
  { id: "about", label: "About RAST", icon: "info" },
  { id: "signout", label: "Sign out", icon: "power", danger: true },
];

export interface StartAccount {
  /** One capital letter for the round avatar. */
  initial: string;
  name: string;
  /** Second line under the name: the account's role. */
  detail: string;
}

export function startAccount(
  user: { displayName?: string | null; username?: string | null; role?: string | null } | null | undefined,
): StartAccount {
  const name = user?.displayName?.trim() || user?.username?.trim() || "Account";
  const initial = Array.from(name)[0]?.toUpperCase() ?? "?";
  const detail = user ? (user.role === "admin" ? "Administrator" : "User") : "";
  return { initial, name, detail };
}
