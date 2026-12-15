# Product

<!-- impeccable:product-schema 1 -->

## Platform

web

## Users

- **Primary:** the person who runs a Linux server and administers RAST on
  it, at home or for a small team. They use RAST from a browser on a laptop
  and from a phone, and also work on the server's own files and deployments.
- **Secondary:** the accounts that administrator creates (family, team
  members), who use files, mail, apps and RAST AI on that server with the
  access their groups and rules give them.

## Product Purpose

RAST turns a Linux server into a self-hosted web desktop, shipped as one Rust
binary: files, mail, terminals, Docker, web app deployment, live metrics,
backups, an App Center and an AI assistant, in windows on one browser
desktop. It succeeds when the server can be run and used day to day from
the browser, safely, by people who are not all administrators.

## Positioning

A real desktop in the browser (windows, taskbar, Start menu, phone layout)
with NAS-grade access control, in one binary with SQLite and no Node.js on
the server. Open source under the AGPL-3.0; paid RAST Pro features live in a
separate package opened by a license from the project owner.

## Operating Context

- Several windows are open at once; the account's windows, their places and
  dialogs are kept in sync live across browser tabs and devices, and come
  back after a reload.
- People bring Windows habits: File Station works like Windows Explorer, the
  taskbar and Start menu like Windows 11, Notepad like Windows Notepad.
- Administrators also open the server's own folders (Server folders, as
  root) and edit configuration there.
- One event stream per tab keeps every window current, including changes
  made outside RAST.

## Capabilities and Constraints

- Frontend: TypeScript without a framework (a small `h()` DOM helper) and
  plain CSS with shared tokens (`frontend/src/styles/tokens.css`), embedded
  in the binary.
- Built-in apps ship with RAST; App Center installs packages from a signed
  catalog. VS Code (App Center) is the code editor for projects.
- Every request runs with the account's own access; File Station's API
  reads and writes files (text reads stop at 4 MiB).
- Terms used in the interface: File Station, App Center, Control Panel, Web
  Apps, RAST AI, home folder, shared folders, Server folders.

## Brand Commitments

- Windows-familiar layouts and behaviour where Windows has an answer.
- Calm layout: sections and rows rather than cards and tiles on working
  screens; low-text tiles with one action in App Center.
- Positive wording: interface copy says what is offered or done; what is
  missing is still stated plainly.
- Plain English explanations in the interface.
- Every screen updates live; no Refresh buttons for routine updates.
- Light and dark themes, wallpapers, and a phone layout.

## Evidence on Hand

- Screenshots in `docs/screenshots/`; documentation in `docs/`.
- No testimonials, customer counts or benchmarks exist: none are to be
  invented.

## Product Principles

1. Familiar beats novel: someone coming from Windows knows where things are.
2. What changes anywhere shows everywhere, live.
3. Safe by default: access rules, an activity log, and no destructive step
   without the person's say.
4. Light footprint: features land without heavy dependencies on the server
   or in the page.

## Accessibility & Inclusion

- Keyboard use across windows, menus and dialogs, with visible focus.
- Light and dark themes; layouts that work at phone widths.
