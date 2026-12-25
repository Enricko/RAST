// The rules for share links as the server keeps them (GET /api/links/rules).
// No page here, so the tests can import it.

export interface LinkRules {
  who: "everyone" | "admins" | "nobody";
  onlyWritable: boolean;
  passwordRequired: boolean;
  maxHours: number;
}

export interface RulesView {
  rules: LinkRules;
  /** The longest the server allows at all. */
  longestHours: number;
}

/** Whole days for the form; hours set some other way stay when left alone. */
export function daysOf(hours: number): number {
  return Math.max(1, Math.round(hours / 24));
}

export function hoursOf(days: number, saved: number): number {
  return days === daysOf(saved) ? saved : days * 24;
}
