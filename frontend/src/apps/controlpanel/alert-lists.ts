// Lists typed into Control Panel → Alerts (addresses, container names).

/**
 * One entry per line (or comma or semicolon), except inside quotes or angle
 * brackets, so `"Doe, Jane" <jane@example.com>` stays one address.
 */
export const lines = (text: string): string[] => {
  const out: string[] = [];
  let current = "";
  let quoted = false;
  let angled = false;
  for (const char of text) {
    if (char === '"') quoted = !quoted;
    else if (char === "<" && !quoted) angled = true;
    else if (char === ">" && !quoted) angled = false;
    if (char === "\n" || ((char === "," || char === ";") && !quoted && !angled)) {
      out.push(current);
      current = "";
      quoted = false;
      angled = false;
    } else current += char;
  }
  out.push(current);
  return out.map((line) => line.trim()).filter(Boolean);
};
