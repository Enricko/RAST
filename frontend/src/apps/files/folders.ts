// Folders dropped from the computer: the browser hands them over as entries
// that have to be walked. No page here, so the tests can import it.

export interface DroppedFile {
  file: File;
  /** Its path below the place it was dropped on, e.g. "Photos/2026/a.jpg". */
  path: string;
}

export interface DroppedTree {
  files: DroppedFile[];
  /** Every folder, the empty ones too: "Photos", "Photos/2026". */
  folders: string[];
}

/** What a computer's own file manager leaves behind; nobody means to send it. */
const LEFT_BEHIND = new Set([".ds_store", "thumbs.db", "desktop.ini"]);

export function isLeftBehind(name: string): boolean {
  return LEFT_BEHIND.has(name.toLowerCase());
}

/** The entries of a drop. Only valid while the drop event is being handled. */
export function droppedEntries(data: DataTransfer | null | undefined): FileSystemEntry[] {
  const entries: FileSystemEntry[] = [];
  for (const item of Array.from(data?.items ?? [])) {
    if (item.kind !== "file" || typeof item.webkitGetAsEntry !== "function") continue;
    const entry = item.webkitGetAsEntry();
    if (entry) entries.push(entry);
  }
  return entries;
}

function childrenOf(folder: FileSystemDirectoryEntry): Promise<FileSystemEntry[]> {
  const reader = folder.createReader();
  const all: FileSystemEntry[] = [];
  return new Promise((resolve, reject) => {
    // Browsers hand out a hundred at a time, and none at the end.
    const next = (): void =>
      reader.readEntries((batch) => {
        if (batch.length === 0) resolve(all);
        else {
          all.push(...batch);
          next();
        }
      }, reject);
    next();
  });
}

/** Walk what was dropped. What the browser cannot read is counted, not fatal. */
export async function readDropped(entries: FileSystemEntry[]): Promise<DroppedTree & { unread: number }> {
  const tree = { files: [] as DroppedFile[], folders: [] as string[], unread: 0 };
  const queue = entries.map((entry) => ({ entry, path: entry.name }));
  for (let at = 0; at < queue.length; at += 1) {
    const { entry, path } = queue[at] as { entry: FileSystemEntry; path: string };
    try {
      if (entry.isDirectory) {
        tree.folders.push(path);
        for (const child of await childrenOf(entry as FileSystemDirectoryEntry)) {
          if (!isLeftBehind(child.name)) queue.push({ entry: child, path: `${path}/${child.name}` });
        }
      } else {
        const file = await new Promise<File>((resolve, reject) => (entry as FileSystemFileEntry).file(resolve, reject));
        tree.files.push({ file, path });
      }
    } catch {
      tree.unread += 1;
    }
  }
  return tree;
}
