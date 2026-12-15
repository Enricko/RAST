// Where a piece of text sits inside a <textarea>. A hidden copy with the
// same box and font lays the text out the same way, and a mark around the
// piece gives its box. Notepad uses it to show the find bar's current match
// while the find box keeps the keyboard, and to scroll the match into view.

/** A box in the text area's content (its padding included, unscrolled). */
export interface TextBox {
  top: number;
  left: number;
  width: number;
  height: number;
}

const COPIED = [
  "boxSizing",
  "paddingTop",
  "paddingRight",
  "paddingBottom",
  "paddingLeft",
  "fontFamily",
  "fontSize",
  "fontWeight",
  "fontStyle",
  "fontStretch",
  "fontVariant",
  "fontFeatureSettings",
  "fontKerning",
  "letterSpacing",
  "wordSpacing",
  "lineHeight",
  "textTransform",
  "textIndent",
  "tabSize",
  "whiteSpace",
  "wordBreak",
  "overflowWrap",
  "direction",
] as const;

/**
 * The box of `start..end` in `area`'s text. Without wrapping only the
 * match's own line is laid out (lines are then all one height); with
 * wrapping, everything before the match and the rest of its line.
 */
export function textBox(area: HTMLTextAreaElement, start: number, end: number): TextBox | null {
  const host = area.parentElement;
  if (!host || area.clientWidth === 0) return null;
  const style = getComputedStyle(area);
  const mirror = document.createElement("div");
  const target = mirror.style as unknown as Record<string, string>;
  const source = style as unknown as Record<string, string>;
  for (const name of COPIED) target[name] = source[name] ?? "";
  mirror.style.position = "absolute";
  mirror.style.visibility = "hidden";
  mirror.style.pointerEvents = "none";
  mirror.style.top = "0";
  mirror.style.left = "0";
  mirror.style.overflow = "hidden";
  mirror.style.border = "0";
  mirror.style.boxSizing = "content-box";
  const padX = (parseFloat(style.paddingLeft) || 0) + (parseFloat(style.paddingRight) || 0);
  mirror.style.width = `${Math.max(0, area.clientWidth - padX)}px`;
  mirror.setAttribute("aria-hidden", "true");

  const text = area.value;
  const lineEnd = text.indexOf("\n", end);
  const after = text.slice(end, lineEnd === -1 ? text.length : lineEnd);
  const wraps = style.whiteSpace !== "pre" && style.whiteSpace !== "nowrap";
  const mark = document.createElement("span");
  mark.textContent = text.slice(start, end) || "​";
  let lineOffset = 0;
  if (wraps) {
    mirror.append(document.createTextNode(text.slice(0, start)), mark, document.createTextNode(after));
  } else {
    const lineBegin = text.lastIndexOf("\n", start - 1) + 1;
    let lines = 0;
    for (let i = text.indexOf("\n"); i !== -1 && i < lineBegin; i = text.indexOf("\n", i + 1)) lines++;
    lineOffset = lines;
    mirror.append(document.createTextNode(text.slice(lineBegin, start)), mark, document.createTextNode(after));
  }
  host.append(mirror);
  try {
    const lineHeight = wraps ? 0 : lineHeightOf(mirror, style);
    return {
      top: mark.offsetTop + lineOffset * lineHeight,
      left: mark.offsetLeft,
      width: Math.max(2, mark.offsetWidth),
      height: mark.offsetHeight,
    };
  } finally {
    mirror.remove();
  }
}

function lineHeightOf(mirror: HTMLElement, style: CSSStyleDeclaration): number {
  const value = parseFloat(style.lineHeight);
  if (Number.isFinite(value) && value > 0) return value;
  const probe = document.createElement("div");
  probe.style.cssText = "position:absolute;visibility:hidden;white-space:pre;padding:0;border:0";
  probe.style.font = style.font;
  probe.textContent = "X";
  mirror.append(probe);
  const height = probe.offsetHeight;
  probe.remove();
  return height;
}

/** Scroll `area` so that `box` is in view, a third of the way down if it moves. */
export function scrollToBox(area: HTMLTextAreaElement, box: TextBox): void {
  const view = area.clientHeight;
  if (box.top < area.scrollTop || box.top + box.height > area.scrollTop + view) {
    area.scrollTop = Math.max(0, box.top - Math.round(view / 3));
  }
  const width = area.clientWidth;
  if (box.left < area.scrollLeft || box.left + box.width > area.scrollLeft + width) {
    area.scrollLeft = Math.max(0, box.left - Math.round(width / 3));
  }
}
