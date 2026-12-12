// Coloured, two-tone file icons for File Station's Explorer-style views.
// Static markup only: no user data ever goes into these strings.

import type { FileCategory } from "./explorer";

const PAGE = (body: string, fold = "#DCE3EA", sheet = "#F7F9FB", edge = "#AEB9C5") =>
  `<path d="M6 2.6h8.4l4.6 4.6v14.2H6z" fill="${sheet}" stroke="${edge}" stroke-width="1" stroke-linejoin="round"/>` +
  `<path d="M14.4 2.6v4.6h4.6z" fill="${fold}" stroke="${edge}" stroke-width="1" stroke-linejoin="round"/>` +
  body;

const BADGE = (color: string, label: string) =>
  `<rect x="3.2" y="12.4" width="12.6" height="6.6" rx="1.4" fill="${color}"/>` +
  `<text x="9.5" y="17.25" text-anchor="middle" font-family="Segoe UI, Arial, sans-serif" font-size="4.6" font-weight="700" fill="#fff">${label}</text>`;

const FILE_ICONS: Record<FileCategory, string> = {
  folder:
    `<path d="M2.6 6.4c0-.9.7-1.6 1.6-1.6h4.6l2 2.2h9c.9 0 1.6.7 1.6 1.6v9.8c0 .9-.7 1.6-1.6 1.6H4.2c-.9 0-1.6-.7-1.6-1.6z" fill="#E0A526"/>` +
    `<path d="M2.6 9.6h18.8v8.8c0 .9-.7 1.6-1.6 1.6H4.2c-.9 0-1.6-.7-1.6-1.6z" fill="#F6C343"/>` +
    `<path d="M2.6 9.6h18.8v1.2H2.6z" fill="#FBD978" opacity=".8"/>`,
  image: PAGE(
    `<rect x="7.8" y="10" width="9.4" height="7.6" rx="1" fill="#3FA2E8"/><circle cx="10.2" cy="12.3" r="1.1" fill="#FFE27A"/><path d="m7.8 17.6 3.2-3.2 2 1.8 1.6-1.5 2.6 2.9z" fill="#2C7D3A"/>`,
  ),
  video: PAGE(`<rect x="7.6" y="10.4" width="9.8" height="7" rx="1.2" fill="#8B5CF6"/><path d="m11.2 12.1 3.1 1.8-3.1 1.8z" fill="#fff"/>`),
  audio: PAGE(
    `<circle cx="10.4" cy="16.2" r="1.7" fill="#E4573D"/><circle cx="15" cy="15.2" r="1.7" fill="#E4573D"/><path d="M12.1 16.2V10.6l4.6-1.1v5.7" fill="none" stroke="#E4573D" stroke-width="1.3"/>`,
  ),
  archive:
    `<rect x="4.6" y="3.6" width="14.8" height="17" rx="1.6" fill="#F2B84B"/><rect x="4.6" y="9.6" width="14.8" height="2.2" fill="#D9952A"/>` +
    `<path d="M11 3.6h2v1.6h-2zM11 6.8h2v1.6h-2zM11 10h2v1.6h-2z" fill="#7A5A1E"/><rect x="10.3" y="12.6" width="3.4" height="3.6" rx=".6" fill="#7A5A1E"/>`,
  pdf: PAGE(BADGE("#D9362B", "PDF")),
  doc: PAGE(BADGE("#2B6CD9", "DOC")),
  sheet: PAGE(BADGE("#1F8F4D", "XLS")),
  slides: PAGE(BADGE("#D9652B", "PPT")),
  code: PAGE(
    `<path d="m10.4 11.2-2.4 2.6 2.4 2.6M14.6 11.2l2.4 2.6-2.4 2.6" fill="none" stroke="#2785D8" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"/>`,
  ),
  text: PAGE(`<path d="M8.6 10.6h7.8M8.6 13h7.8M8.6 15.4h7.8M8.6 17.8h4.6" stroke="#7E8B99" stroke-width="1.1" stroke-linecap="round"/>`),
  file: PAGE(""),
};


function svgFrom(markup: string, size: number, className: string): SVGSVGElement {
  const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("width", String(size));
  svg.setAttribute("height", String(size));
  svg.setAttribute("aria-hidden", "true");
  svg.setAttribute("focusable", "false");
  svg.classList.add("icon", className);
  svg.innerHTML = markup;
  return svg;
}

/** A coloured file-type icon (folder, image, PDF ...). */
export function fileTypeIcon(category: FileCategory, size: number): SVGSVGElement {
  return svgFrom(FILE_ICONS[category] ?? FILE_ICONS.file, size, "fx-type-icon");
}
