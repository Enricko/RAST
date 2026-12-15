---
version: 1
slug: "frontend-src-apps-notepad-index-ts"
primary_target: "frontend/src/apps/notepad/index.ts"
related_targets: ["frontend/src/styles/notepad.css","frontend/src/apps/files/station.ts"]
---

# Surface brief: Notepad (built-in app window)

- **Scope:** the Notepad window (`frontend/src/apps/notepad/`, `frontend/src/styles/notepad.css`) and how File Station opens text files in it. Replaces the Code Editor package, which leaves App Center.
- **Mode:** Operate.
- **Audience:** RAST's administrator and the accounts they made: server configuration (also extensionless files and Server folders, as root), notes and plain text, logs up to 4 MB, quick code edits without starting VS Code.
- **Job:** read any text file at once, change it, save it; follow changes made elsewhere.
- **Constraints:** RAST tokens and components only; light and dark follow the desktop; phone widths; positive wording; live updates; saved window state under 4 KiB; textarea text kept out of the desktop's typed-text sync (`data-sync="off"`).
- **Open decisions:** none.

## Direction contract

**THESIS:** Notepad is the shortest way from a text file to its words: a double-click in File Station opens it, plain text fills the window, Ctrl+S puts it back. It refuses the mini-IDE that the Code Editor was (file tree, syntax colours, gutters); VS Code owns that job.

**OWN-WORLD:** RAST's own neutrals (`--surface`, `--surface-2`, `--border`) with the accent only for focus, selection, the active tab and the primary action. Chrome in `--font-sans`, the page in `--font-mono`. Windows 11 Notepad's language: tab strip, a File/Edit/View menu bar with the gear at its right, a floating find card, one status bar with hairline dividers.

**STORY:** The person double-clicks a note, an nginx config in Server folders or a 3 MB log. It opens in a tab at once; they read, find, change a line, press Ctrl+S. When the server's copy changes (RAST AI, another tab, a process writing the log) the text follows and keeps their place; with unsaved work, Notepad asks which to keep.

**FIRST VIEWPORT:** Title "name — Notepad". Tabs row (36px): name, unsaved dot, close, then New tab. Menu row (34px): File, Edit, View; Settings at the right. The text from line one, 14px mono, 12px/16px padding, no gutter. Status bar (26px): the place chip (Home, a shared folder, or "Server · root" in the warning tint, with a live dot that lights when the server's copy changes and Notepad catches up), then Ln/Col, characters, zoom, line endings, encoding. Primary action: Save (Ctrl+S); the tab's dot carries unsaved state.

**FORM:** Windows 11 Notepad. seed: none (pinned) "kita buat semacam notepad seperti di windows agar bisa baca isi file nya".

**FINISH:** "unreviewed and undocumented is unfinished; this build ends with the finish review, the verdict, DESIGN.md, and every shipping raster carrying its provenance"
