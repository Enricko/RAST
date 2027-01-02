/// <reference types="vite/client" />
// Where the built pictures are (see previews.ts). On its own, since only
// Vite knows `import.meta.glob`.

import { previewsOf } from "./previews";

const FILES = import.meta.glob<string>("./previews/*.webp", { eager: true, query: "?url", import: "default" });

export interface Picture {
  text: string;
  large: string;
  small: string;
}

/** The pictures of a package, an app or a component, best first. */
export function picturesOf(id: string | null | undefined): Picture[] {
  return previewsOf(id).flatMap(({ file, text }) => {
    const large = FILES[`./previews/${file}.webp`];
    const small = FILES[`./previews/${file}-s.webp`];
    return large && small ? [{ text, large, small }] : [];
  });
}
