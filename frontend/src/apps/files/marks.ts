// The account's color tags and recently opened files, as the server keeps
// them (they follow renames, moves and the recycle bin there).

import type { ApiClient } from "../../core/api";
import type { FileEntry } from "../../core/types";

export type TagColor = "red" | "orange" | "yellow" | "green" | "blue" | "purple" | "gray";

export const TAGS: Array<{ id: TagColor; label: string }> = [
  { id: "red", label: "Red" },
  { id: "orange", label: "Orange" },
  { id: "yellow", label: "Yellow" },
  { id: "green", label: "Green" },
  { id: "blue", label: "Blue" },
  { id: "purple", label: "Purple" },
  { id: "gray", label: "Gray" },
];

export function isTagColor(value: unknown): value is TagColor {
  return TAGS.some((tag) => tag.id === value);
}

export function tagLabel(color: TagColor): string {
  return TAGS.find((tag) => tag.id === color)?.label ?? color;
}

export interface RecentFile extends FileEntry {
  openedAt: number;
}

type TagMap = Map<string, TagColor[]>;

/** `{tags: {path: [color]}}`, whatever else the answer holds. */
export function readTags(answer: unknown): TagMap {
  const tags = (answer as { tags?: unknown } | null)?.tags;
  const map: TagMap = new Map();
  if (!tags || typeof tags !== "object") return map;
  for (const [path, colors] of Object.entries(tags)) {
    const known = Array.isArray(colors) ? colors.filter(isTagColor) : [];
    if (known.length > 0) map.set(path, known);
  }
  return map;
}

/** Whether a click on `color` puts it on `paths` (else it comes off all of them). */
export function wouldTag(tags: TagMap, paths: string[], color: TagColor): boolean {
  return !paths.every((path) => tags.get(path)?.includes(color));
}

export class FileMarks {
  tags: TagMap = new Map();

  constructor(private readonly api: ApiClient) {}

  of(path: string): TagColor[] {
    return this.tags.get(path) ?? [];
  }

  /** The colors in use, in their usual order. */
  used(): TagColor[] {
    const used = new Set([...this.tags.values()].flat());
    return TAGS.map((tag) => tag.id).filter((color) => used.has(color));
  }

  /** Read them again; true when something changed. */
  async load(): Promise<boolean> {
    return this.take(await this.api.get("/api/files/tags"));
  }

  async toggle(paths: string[], color: TagColor): Promise<void> {
    this.take(await this.api.post("/api/files/tags", { paths, color, on: wouldTag(this.tags, paths, color) }));
  }

  private take(answer: unknown): boolean {
    const next = readTags(answer);
    const same =
      next.size === this.tags.size && [...next].every(([path, colors]) => this.tags.get(path)?.join() === colors.join());
    this.tags = next;
    return !same;
  }

  async recents(): Promise<RecentFile[]> {
    const answer = await this.api.get<{ items?: RecentFile[] }>("/api/files/recents");
    return Array.isArray(answer?.items) ? answer.items : [];
  }

  /** Noted in passing: opening the file never waits for it. */
  opened(path: string): void {
    void this.api.post("/api/files/recents", { path }).catch(() => undefined);
  }

  async forgetRecents(path?: string): Promise<void> {
    await this.api.del("/api/files/recents", path ? { path } : undefined);
  }
}
