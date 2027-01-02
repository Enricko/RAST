// The pictures on a page: one large, the others in a row below it, and each
// of them over the whole window.

import { h } from "../../core/dom";
import { iconSvg } from "../../core/icons";
import { modal } from "../../core/ui";
import type { Picture } from "./preview-files";

function image(src: string, text: string, now = false): HTMLImageElement {
  const img = h("img", { class: "ac-picture" });
  // A page is drawn anew whenever something about it changes: what is there already must not blink.
  img.decoding = now ? "sync" : "async";
  img.alt = text;
  img.src = src;
  img.draggable = false;
  return img;
}

/** Small pictures to choose from. The one that shows is pressed, so the account's other devices follow. */
function row(pictures: Picture[], at: number, choose: (at: number) => void): HTMLElement | null {
  if (pictures.length < 2) return null;
  return h(
    "div",
    { class: "ac-thumbs", role: "group", ariaLabel: "Pictures" },
    ...pictures.map((picture, i) => {
      const button = h("button", { class: "ac-thumb", type: "button", title: picture.text, ariaLabel: picture.text, ariaPressed: i === at }, image(picture.small, ""));
      button.addEventListener("click", () => choose(i));
      return button;
    }),
  );
}

function press(thumbs: HTMLElement | null, at: number): void {
  thumbs?.querySelectorAll(".ac-thumb").forEach((thumb, i) => thumb.setAttribute("aria-pressed", String(i === at)));
}

/** Without pictures (a package from GitHub) the page shows the icon in their place. */
export function gallery(o: { name: string; pictures: Picture[]; at: number; icon: HTMLElement; onChoose: (at: number) => void; onOpen: (at: number) => void }): HTMLElement {
  const { pictures, name } = o;
  let at = Math.min(Math.max(o.at, 0), Math.max(pictures.length - 1, 0));
  const first = pictures[at];
  if (!first) return h("div", { class: "ac-gallery" }, h("div", { class: "ac-stage is-icon", ariaHidden: true }, o.icon));
  const caption = h("figcaption", { class: "ac-caption" }, first.text);
  const stage = h("button", { class: "ac-stage", type: "button", title: "Show it larger", ariaLabel: `Show the picture of ${name} larger` }, image(first.large, first.text, true));
  stage.addEventListener("click", () => o.onOpen(at));
  const thumbs = row(pictures, at, (next) => {
    const picture = pictures[next];
    if (!picture) return;
    at = next;
    stage.replaceChildren(image(picture.large, picture.text, true));
    caption.textContent = picture.text;
    press(thumbs, at);
    o.onChoose(at);
  });
  return h("figure", { class: "ac-gallery" }, stage, caption, thumbs);
}

/** A picture over the whole window; the arrow keys go through the others. */
export function showPicture(o: { name: string; pictures: Picture[]; at: number; within: HTMLElement; onChoose: (at: number) => void }): void {
  const { pictures } = o;
  let at = Math.min(Math.max(o.at, 0), pictures.length - 1);
  const first = pictures[at];
  if (!first) return;
  const stage = h("div", { class: "ac-viewer-stage" }, image(first.large, first.text, true));
  const caption = h("p", { class: "ac-caption", ariaLive: "polite" }, first.text);
  const count = h("span", { class: "ac-viewer-count" });
  const show = (): void => {
    count.textContent = `${at + 1} of ${pictures.length}`;
  };
  const choose = (next: number): void => {
    at = (next + pictures.length) % pictures.length;
    const picture = pictures[at]!;
    stage.replaceChildren(image(picture.large, picture.text, true));
    caption.textContent = picture.text;
    show();
    o.onChoose(at);
  };
  const step = (by: number, icon: string, label: string): HTMLElement => {
    const button = h("button", { class: "btn btn-ghost btn-icon btn-sm", type: "button", title: label, ariaLabel: label }, iconSvg(icon, 18));
    button.addEventListener("click", () => choose(at + by));
    return button;
  };
  show();
  const steps = pictures.length > 1 ? h("div", { class: "ac-steps" }, step(-1, "chevronLeft", "Previous picture"), count, step(1, "chevronRight", "Next picture")) : null;
  const body = h("div", { class: "ac-viewer", tabIndex: -1 }, stage, h("div", { class: "ac-viewer-foot" }, caption, steps));
  modal({ title: o.name, body, wide: true, within: o.within });
  const dialog = body.closest<HTMLElement>(".modal");
  dialog?.classList.add("ac-viewer-dialog");
  dialog?.parentElement?.classList.add("ac-viewer-room");
  dialog?.addEventListener("keydown", (event) => {
    if (pictures.length < 2 || (event.key !== "ArrowLeft" && event.key !== "ArrowRight")) return;
    event.preventDefault();
    choose(at + (event.key === "ArrowLeft" ? -1 : 1));
  });
}
