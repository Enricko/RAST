# App packages

An `app` package is a desktop app that App Center installs from the official
catalog: a window, and optionally a server program RAST runs next to itself.
RAST AI is the first (package `ai-agent`, app id `agent`), so it updates
through App Center instead of RAST releases.

## Manifest

A package manifest (`docs/rast-package.schema.json`) with `"type": "app"` and
an `app` section; the `runtime` section is optional:

```json
"app": {
  "id": "agent",
  "window": {
    "entry": "ui/app.js",
    "styles": ["ui/app.css"],
    "sdk": 1,
    "singleton": true,
    "defaultSize": {"w": 1080, "h": 720}
  },
  "server": {
    "executable": "bin/rast-ai-agent",
    "hostApi": 1,
    "apiPrefix": "/api/ai",
    "eventPrefix": "ai."
  }
}
```

- `id`: the desktop app id. A package app with a built-in app's id takes its
  place (its window, its `/api/<segment>`, its access rules).
- `window.opens` (optional): files the window opens, offered in File
  Station's menu, preview and details as "Open in <app>": a kind (`text`,
  `image`, `pdf`, as File Station recognizes them) or an extension with its
  dot (`.py`), at most 64. The app opens with the parameters `{ path }`; a
  file without a preview opens in the first such app on a double-click.
  From RAST 0.15.2 also addresses, `web` (websites) and `localhost`
  (programs on this server, for administrators): links anywhere in RAST open
  in the app. See [Links](#links). An older RAST lists a version with one of
  the two as unsupported in App Center and keeps the one installed.
- `window.widgets` (optional, a module window only): desktop widgets the app
  brings, at most 4, each `{ name, title, description?, addOnInstall? }`
  (`name` is lowercase letters, digits and `-`, up to 32; `title` up to 40
  characters). On the desktop a widget's id is `<app id>:<name>` and it is
  listed under the app in the Widgets gallery. With `addOnInstall: true` the
  widget is put on every account's desktop when the package is first
  installed (not on updates); uninstalling the package takes the app's
  widgets off every desktop. A widget shows only to accounts that may open
  the app. See [Widgets](#widgets) for the module side.
- `window.webAppTabs` (optional, a module window only; RAST 0.15 and
  later): tabs the app adds to each web app's page in Web Apps, after Web
  Apps' own (Overview to Settings), at most 2, each `{ name, title }`
  (`name` as for widgets; `title` up to 24 characters). A tab's id is
  `<app id>:<name>`, and Web Apps keeps it as the page's tab
  (`{ project, tab: "<app id>:<name>" }`). A tab shows only to accounts that
  may open the app; it leaves the page when the package is removed or the
  account loses the app, and opens again on the new version after an
  update. An older RAST lists a version with this field as unsupported in
  App Center and keeps the one installed. See
  [Tabs on a web app's page](#tabs-on-a-web-apps-page) for the module side.
- Access: an app with only a window may be opened by every account unless a
  group or account rule says otherwise (it does only what the person could
  do through RAST's API); an app with a server program needs an
  administrator's grant. Both are listed in the access rules.
- A web page window: `window.entry` names an `.html` page (e.g.
  `web/index.html`, with `sdk: 1` and no `styles`), a self-contained web
  app such as the Craft apps' WebAssembly builds. The desktop shows it in a
  frame sandboxed without `allow-same-origin`, so it runs in an opaque
  origin: no session, no RAST API, no browser storage of its own, and it
  may reach the web.
  RAST serves the page's folder at `/api/appweb/<key>/…` (`key` = HMAC of
  app id, version, revision and the bridge's generation with the server's
  secret, given only with `/api/appfiles`) without a sign-in, with `.wasm`
  as `application/wasm`, `Access-Control-Allow-Origin: *` and the policy
  `WEB_CSP` in `src/apphost/proxy.rs` (inline scripts and
  `'wasm-unsafe-eval'` allowed in the sandbox).
- The page itself comes with RAST's bridge script
  (`src/apphost/web_bridge.js`, uncached): for an app that follows
  ArtCraft's Craft web host contract (craft-web-host, craft-web-api) it
  turns on the same-document host mode (`data-host="page"` on the page's
  canvas) and relays between the app and its window with `postMessage`.
  The window opens `{ path }` in the app, stores its saves (Save writes the
  open file; Save As and exports ask for a folder), and answers other apps'
  requests (`ctx.desktop.request`) through the app's page command API.
  A save says a name only, so each document gets a name of its own: while
  the app has another file called `Report.docx`, the one from `/Drafts` is
  handed over as `Report (Drafts).docx`. The app says by its list, asked
  right after a save, which document it was; what stays unclear asks the
  person where it goes. A file the page's own picker got counts as a
  document once that list has it, since it may as well be a picture to
  insert.
  Autosave: a document with a file (opened from the person's files, or
  saved once) saves itself 2 s after the person (or RAST AI) paused, and
  every 30 s while they keep typing. The window finds the document in front
  and saves it through the page command API: `ui.inspect` and
  `engine.execute {command: "file.save"}` (WordCraft), else `ui.state` and
  `ui.command {id: "file.save"}` (PdfCraft); an app without a `file.save`
  command saves when the person says. A new document's first Save asks
  for a folder, as before. Every save names the version of the file it
  began from (`was`, see [API.md](API.md)), so it never takes the place of
  what another screen saved: the server refuses it, and the window puts it
  in a file of its own beside the document. When the file changed and
  nothing waits to be saved here, the window reads it again and closes the
  older copy in the app, at the person's place: by `file.open`,
  `file.closeDocument`, `document.selection`, `select.range` and
  `ui.wheel` (WordCraft), or `file.close`, `view.next_tab` and `ui.wheel`
  (PdfCraft). It waits while a dialog of the app is open (`ui.inspect`
  says `focused: false` then, `ui.state` names its `dialog`). An app
  without these commands keeps what it shows. While
  others are on the desktop AutoSave comes 1 s after a pause and every 4 s
  while somebody types. Such an app's window shows an AutoSave switch
  in its title bar (`WindowHandle.setTitleTools`); the window saves the
  person's choice with its state (`{path, autosave: false}`). A document
  left behind with changes comes forward for its save, after 5 s of rest
  while the keyboard is in the app. In
  WordCraft, whose own AutoSave switch a browser locks, the page's bridge
  finds that switch in the app's `screenshot()` and lays the window's
  switch over it (`autosave` / `autosave-set` / `autosave-placed`
  messages); the window's title bar keeps its own switch only when the
  page found none.
  The page opens as `<page>?control`, the contract's opt-in for that API
  (PdfCraft and FigCraft put `window.<app>` on the page only then; a page
  that knows no such flag ignores it).
  Such a window may name the files it opens in `opens` (RAST 0.9.20 and
  later). Any web page app may follow the contract (RAST 0.9.21 and
  later): an element with an `id` and `data-rast-app` (the app's name,
  e.g. `<main id="notes" data-rast-app="notes">`) stands for the Craft
  canvas; the app listens for `<name>:open` (`detail: {name, bytes}`) and
  `<name>:saved` on it, dispatches `<name>:ready`, `<name>:save`
  (`{name, bytes, id, saveAs}`), `<name>:dirty` and `<name>:failed` on it,
  and answers requests with `window.<name>.request(method, params)` (a
  promise). While a request waits, the bridge fires `popstate` on the page
  every quarter second: an app that reads its requests only while it draws
  (eframe draws on `popstate`, PdfCraft 0.23 waits for a frame) answers.
- A helper from RAST's own page (`hostApi` 20): the window around the page
  may send `{rastWeb: 1, kind: "run", code}` with a `MessagePort`; the
  bridge loads `code` as a module inside the page's sandbox and calls its
  default export with that port. An app that shows a desktop to somebody
  else needs it for pages RAST's page may not look into. Only the page's
  own window is heard, which can do as much in RAST already; the helper has
  the page's rights and no others. What comes back over the port is the
  page's word: check it like anything from a web page.
- Files for every web page (RAST 0.12.0 and later): the bridge
  answers the page's file pickers and downloads with the person's RAST
  files. A click on, or `click()`/`showPicker()` of, an
  `<input type="file">` (not a folder input) asks the window (`pick`, with
  the input's `accept` and `multiple`), which shows a File Station picker
  of the files the input takes (every file on request) and hands the chosen
  ones back (`picked`, at most 512 MB): they fill the input, which then
  fires `input` and `change` (`cancel` when the person closes the picker).
  A link with `download` to the page's own bytes (`blob:` or `data:`) is
  handed to the window as a save with `download`, which the person saves
  in a folder they pick. An app that follows the contract and saves a file
  under the name of the one it opened this way (`saveAs` false) writes that
  file, and a reload of the desktop opens it in the app again.
- The app's own files from the browser's cache (RAST 0.12.0 and
  later): a browser caches nothing for the page's sandboxed frame (it has
  no origin of its own), so every start downloaded the whole app again
  (PdfCraft is 117 MB). The page's `fetch` of a file in its own folder
  (`/api/appweb/<key>/…`, not a page, no query) asks the window (`fetch`,
  answered at once by `fetch-open`, then by `fetched` with the bytes),
  which keeps the files in the browser's Cache Storage for RAST's address
  (`rast-web-app:<appId>`, one version of the app at a time; filled on the
  first start, with its progress on the window). A window that does not
  answer within 3 seconds leaves the fetch to the network. RAST takes the
  page's `<link rel="preload" as="fetch">` out of it, since a preload would
  download the file again. Until the app says it runs (and the document it
  had open is back), its window shows the app's icon and name; a page
  without a Craft canvas shows once it loaded.
- Fonts for web pages (RAST 0.12.0 and later): the page's
  `window.queryLocalFonts()` answers with the fonts RAST keeps for the apps
  (`/api/fonts`: Word's measures, Google Docs' fonts and what an
  administrator added) in place of the computer's own, which a sandboxed
  frame is denied. The bridge asks the window for the list (`fonts`,
  answered by `fonts-list`) and each `FontData.blob()` for a font's bytes
  (`font`, answered by `font-bytes`), which the window keeps in the
  browser's Cache Storage (`rast-fonts`, by version). A window that does
  not answer within 10 seconds leaves the browser's own. In WordCraft the
  window runs Load System Installed Fonts (`font.loadSystem`) once a
  document is open, and again when RAST has fetched more of its set.
- Storage for web pages (RAST 0.9.21 and later): RAST's storage script
  (`src/apphost/web_storage.js`, before the bridge) gives the page
  `localStorage` and `indexedDB`, which the window keeps for the account on
  the server (`/api/webstorage/<appId>`, table `web_storage`): an app's
  settings and what it keeps follow the account to every browser, and each
  account has its own. The frame's name carries the account's
  `localStorage` of the app into the page before its modules run (5 MB at
  most); IndexedDB covers databases with versions, object stores with or
  without a key path and key generator, `put`, `add`, `get`, `getKey`,
  `getAll`, `getAllKeys`, `count`, `delete` and `clear` by key or key
  range, and transactions that commit or abort whole (indexes and cursors
  throw `NotSupportedError`). One app keeps at most 256 MB for an account.
- `window.entry`: an ES module whose default export is `{ mount(ctx, sdk) }`;
  RAST serves the entry's folder at
  `/api/appfiles/<appId>/<version>/<revision>/…` (immutable per version). RAST
  sends scripts, sheets, WebAssembly and fonts compressed from a copy it makes
  in the background after the install, so a package brings the plain files.
- `server.apiPrefix`: `/api/<segment>`, a segment RAST does not use itself
  (`HOST_API_SEGMENTS` in `src/packages/manifest.rs`).
- `server.eventPrefix`: the only live event kinds and audit actions the app
  may publish.
- `server.webSockets` (RAST with host API 12): 1 to 4 exact paths below
  `apiPrefix` that take WebSocket connections from the RAST page, each 1 to 4
  segments of lower-case letters, digits, `.`, `_` and `-` (64 characters at
  most). A RAST without host API 12 refuses the field, so a package that uses
  it sets `minRastVersion` to the first RAST with 12. A WebSocket request to
  any other path goes through the plain proxy, which drops `Upgrade`. See the
  `hostApi` 12 note below.
- `server.sessions` (RAST with host API 13): `{kinds, stream}`. `kinds` lists
  1 kind without duplicates; the only kind is `browser`. `stream` is the
  package's stream program, a relative path inside the package, checked at
  install by the rules of `executable` (no absolute path, no `..`, no `.`
  segment, no backslash or control character, at most 255 characters). The
  root helper checks it again at every start: a regular file in the version
  folder, owned by `rast` or root and closed to writes by group and others.
  A RAST without host API 13 refuses the field, so a package that uses it sets
  `minRastVersion` to the first RAST with 13. See the `hostApi` 13 note below.
- `server.webApps` (RAST with host API 14): `true` asks to see and deploy the
  server's web apps (`/v1/webapps…`). An administrator still has to allow it.
  A RAST without host API 14 refuses the field, so a package that uses it sets
  `minRastVersion` to the first RAST with 14. See the `hostApi` 14 note below.
  From host API 15 the same permission also hands over the files of apps from
  Git and makes previews (see the `hostApi` 15 note).
- `server.engine` (RAST with host API 16): `true` asks to run web apps through
  the app engine (`/v1/engine…`). An administrator still has to allow it. A
  RAST without host API 16 refuses the field, so a package that uses it sets
  `minRastVersion` to the first RAST with 16. See the `hostApi` 16 note below.
- `site` (RAST 0.15.2 or newer): `{folder, addresses}`, web addresses
  of the app's own; see [below](#web-addresses-of-an-apps-own). A RAST that
  does not know the field refuses the manifest, so a package that uses it sets
  `minRastVersion`.

## Web addresses of an app's own

A page in RAST's window runs at RAST's own address, with the person's sign-in
in reach. An app that shows what it does not trust (RAST Browser's websites)
needs a page with an address apart from that. `app.site` gives it up to four:

```json
"site": {
  "folder": "site",
  "addresses": [
    {"name": "web", "title": "Websites"},
    {"name": "local", "title": "Localhost"}
  ]
}
```

`folder` is a folder of the package, apart from the window's; `name` is 1 to 32
lowercase letters, digits or dashes, unique in the app, and `title` (40
characters at most) tells administrators what the address is for.

An administrator chooses a domain name for each, in the app's window. The web
apps' listener (`apps_bind`) answers there, in RAST's server and in
`rast-domains.service`, with the folder's files and nothing else: `GET` and
`HEAD`, `/` is `index.html`, no sign-in, no cookies, no API, nothing of the
app's server. So the files are public: they hold no secret, and what a page
needs of RAST its window hands it (a `MessagePort` in a `postMessage`, after
both checked the other's origin).

- Answers carry `Cache-Control: no-cache` with an `ETag` (a file asked for with
  its build's number, `?v=…`, is kept for a day), `nosniff`,
  `Origin-Agent-Cluster: ?1` (a process of its own where the browser can) and
  `Content-Security-Policy: frame-ancestors 'self' <public_url>`: only RAST's
  own page shows an address in a frame. A name needs `public_url` for that; a
  name ending in `.localhost` opens on the computer RAST is opened on, over
  HTTP at `apps_bind`'s port.
- A visitor who came over HTTP is sent to HTTPS (service workers need it).
- RAST refuses names that lead to RAST, to a web app, under another app's
  address, or that it uses for its own checks.
- Pages under the same domain can set cookies for each other: `rast.example.com`
  gets those a page at `browser.example.com` sets for `example.com`. RAST goes by
  the session that is its own, and an app that shows hostile pages is best
  given names under another domain.

| Route | |
| --- | --- |
| `GET /api/appsites/{appId}` | People who may open the app: `{addresses: [{name, title, host, url}], rast}`; `host` and `url` are `null` until a name is chosen, `rast` is the address RAST has to be open at to show them. Administrators also get `setup: {base, listening}`: the domain web apps get names under, and whether `apps_bind` is on |
| `PUT /api/appsites/{appId}` | Administrators: `{addresses: {"<name>": "browser.example.com"}}`; `null` gives a name up, and addresses left out stay. Audited as `app.site`, and told to everyone as the live event `app.site` `{app}` |
| `POST /api/appsites/{appId}/check` | Administrators: follows the names the way visitors do → `{addresses: [{name, host, state, detail}]}`, `state` `live` when it opens here, or the stop it ends at (as for a web app's domain) |

## A page for people without an account

An app may have one page that opens without a sign-in, for people somebody
invited (`hostApi` 21; a RAST without it refuses the field):

```json
"guests": {
  "entry": "guest/page.js",
  "styles": ["guest/page.css"],
  "webSocket": "/api/remote/guest"
}
```

`entry` is an ES module and `styles` up to four stylesheets in the same folder,
which is apart from the window's: its files are public. `webSocket` is a path
below `apiPrefix` that is none of `app.server.webSockets`.

The page is at `/guest/{appId}` on RAST's own address once an administrator
allows it, in the app's window; until then the address answers 404. It is an
empty document that loads the styles and the module. RAST gives it no session,
looks at no cookie, and has no API for it but one WebSocket,
`/guest/{appId}/live`:

- The page sends `{"type":"rast.start"}` as its first message within 10 seconds
  and gets `{"type":"rast.ready"}`. From then on messages pass unchanged, up to
  512 KiB from the page and 1 MiB to it.
- The app's server gets the upgrade at `webSocket` with `X-Rast-Token`,
  `X-Rast-Guest: 1`, `X-Rast-Client-Ip` and `X-Rast-Guests-Since`, and without
  `X-Rast-User`. An account's request to the same path has `X-Rast-User` and
  never `X-Rast-Guest`: the server checks for it.
- **The server says whom it knows** with the message `{"type":"rast.guest"}`, once
  the secret was right; RAST keeps it for itself. Until then the visitor is a
  stranger with 8 seconds in all, whom the server may tell why it refuses them
  before it closes. 48 strangers and 16 known
  guests fit in the server, apart from the accounts' connections and from each
  other; 8 connections for one address (one /64 of IPv6), and 60 pages and
  connections in 5 minutes, then 429. When 16 are inside, the next one is closed
  with 1013.
- Closing the page for guests ends open connections with 4403.
  `X-Rast-Guests-Since` is when an administrator allowed it (unix
  milliseconds): the server refuses secrets made before that, so that a link
  from before it was closed stays dead when it is allowed again. Removing the
  app closes its page.

**The app decides who may do what.** Anybody may open the address, so the server
gives nothing away until the page names a secret that the app made: at least 128
random bits that run out, carried in the address's `#…`, which never reaches a
server or a log. The page tells the server in its first message.

| Route | |
| --- | --- |
| `GET /api/appguests/{appId}` | People who may open the app: `{allowed, since, path, origin}`; `since` as in the header, `origin` is `public_url`, or `null` |
| `PUT /api/appguests/{appId}` | Administrators: `{allowed: true}`. Audited as `app.guests`, and told to everyone as the live event `app.guests` `{app}` |

## The server program

RAST has the default version's `executable` run as a system user of its own,
`rast-app-<app id>` (ids over 22 characters get a shortened name with a hash),
in a systemd unit of the same name, `rast-app-<app id>.service`. RAST's root
helper creates the user and starts the unit (`docs/TERMINAL.md`, the `app`
op); the unit clears the environment and systemd restarts the program (1 s
up to 60 s apart) when it stops. The unit stops when `rast.service` stops,
and RAST starts it again with a new token. Apps without a server program
(window only) have neither a user, a unit nor a host socket.

Without a root helper that serves `apps`, the server stays stopped and App
Center tells an administrator to turn the helper on or restart it. RAST asks
again every 30 seconds. The setting `app_servers_same_user` (development
only, `docs/CONFIGURATION.md`) runs the program as RAST's own user instead.

What the program sees:

- Its own folders under RAST's data folder: its version folder (read only),
  `data/` (read and write), `app/` and `host/`. `/var/lib/rast` shows only
  those folders.
- A `/tmp` of its own, a read-only system, a private `/dev`, an empty
  capability set, and its own limits (memory 1 G, 256 tasks). Operators tune them with a drop-in
  in `/etc/systemd/system/rast-app-<app id>.service.d/`.
- The network as before: the internet, the LAN and loopback.
- Its output in its own journal: `journalctl -u rast-app-<app id>`. App
  Center shows the last lines when the server stopped.

| Variable | Meaning |
| --- | --- |
| `RAST_APP_SOCKET` | where the app listens (HTTP/1.1 over a Unix socket): `<data dir>/apps/<app id>/app/app.sock` |
| `RAST_HOST_SOCKET` | RAST's host API: `<data dir>/apps/<app id>/host/host.sock` |
| `RAST_APP_TOKEN` | this start's secret: RAST sends it as `X-Rast-Token`, the app as `Authorization: Bearer`. The same secret is the credential `$CREDENTIALS_DIRECTORY/rast-app-token`; read the credential first and keep `RAST_APP_TOKEN` as the fallback for older RASTs |
| `RAST_APP_DATA` | the app's own folder (0700, owned by the app's user, also `HOME` and the working directory), kept across updates |
| `RAST_APP_ID`, `RAST_APP_VERSION`, `RAST_VERSION`, `RAST_HOST_API` | what runs |
| `RAST_<NAME>_CLIENT_ID`, `RAST_<NAME>_CLIENT_SECRET` | passed on from RAST's own environment when set there (e.g. `/etc/rast/rast.env`): OAuth clients for the app's sign-ins, such as RAST AI's `RAST_ANTIGRAVITY_CLIENT_*`, `RAST_GEMINI_CLI_CLIENT_*` and `RAST_IFLOW_CLIENT_*`. Nothing else of RAST's environment reaches the app; restart `rast.service` after changing them |

Requests below `apiPrefix` reach the app after RAST's sign-in, CSRF and access
checks, without cookies or `Authorization`, with `X-Rast-Token`,
`X-Rast-User` (JSON `{id, username, displayName, role, admin}`) and
`X-Rast-Client-Ip`. Cookies the app sets stay out of the browser.

Sockets. Each lives in a folder of its own, so the setgid folder gives the
socket the other side's group:

| Socket | Folder | Who creates it | Who connects |
| --- | --- | --- | --- |
| `app/app.sock` | `rast-app-<app id>:rast`, 2750 | the app | RAST, through the `rast` group |
| `host/host.sock` | `rast:rast-app-<app id>`, 2750 | RAST (mode 0660) | the app, through its own group |

- Listen on `app.sock` with a group-reachable mode such as 0660 (RAST AI
  1.21.0 sets it), and remove a stale socket file first. A unit starts with
  `UMask=0007`, so a program that sets no mode (RAST Web) gets a
  group-reachable socket from the umask.
- The app can only connect to `host.sock`; the folder is read only for it.
- Each side checks the other's user after connecting: RAST drops a
  connection to `app.sock` whose peer is not the app's user before it writes
  a byte, and the host API answers only the app's user and then checks the
  token.
- A program from before this (RAST AI up to 1.20.0) sets 0600 on `app.sock`.
  When a connect fails with a permission error, RAST asks the helper once
  per socket to open it to the `rast` group (`open-socket`).

## Host API v1

Over `host.sock`, each request with the app's token. The routes and their
answers are listed in `src/apphost/host_api.rs`: info (RAST's version, the
app's folders, RAST's private paths), accounts, groups, an account's app
access, live events (`{events:[…]}` keeps their order), audit entries, File
Station operations as an account (list, read, search, write, mkdir; File
Station's checks, quota and live updates), commands (as root through the
Terminal helper, or in an account's sandbox), and RAST AI's one-time data
handover (`src/apphost/migrate.rs`). A version's routes never change meaning;
new routes come with later versions.

An app that opens this server's ports for people keeps RAST's own out of
them: `ownPorts` in `/v1/info` lists those RAST listens on (RAST 0.15.2
or newer), and every answer of RAST's carries the header `x-rast: 1`,
also through a web server in front of it.

The command and session routes are for RAST AI only (app `agent` of package
`ai-agent`, set in `PRIVILEGED_HOST_APPS` in `src/apphost/host_api.rs`):
`/v1/terminal/status`, `/v1/terminal/run`, `/v1/terminal/run-result`,
`/v1/sandbox/{userId}`, `/v1/sandbox/run`, `/v1/sandbox/run-result`,
`POST /v1/users/{id}/window-sessions` and `DELETE
/v1/users/{id}/window-sessions/{sessionId}`. Any other app gets 403 with the
code `not_granted`. `/v1/sandbox/*` keeps its per-account sandbox check. An
administrator rule for `/v1/terminal/*` is planned, after RAST AI's document
conversion, browser and guarded read-only commands get routes of their own.
The `hostApi` notes below describe these routes as RAST AI uses them.

`hostApi` 2 (in `/v1/info`) adds what a window of a web page app on the
server needs (RAST AI's app windows, which keep working in WordCraft when
the person closes RAST): RAST's own address on the server (`localUrl`), a
web page app's page for an account that may open it (`web` in
`/v1/users/{id}/apps/{appId}`; RAST serves its files by the key in that
path alone), an account's files as bytes (`POST /v1/files/bytes` to read,
`PUT /v1/files/bytes?userId=&path=` to write, at most 64 MiB), and an
account's storage of a web page app (`/v1/users/{id}/webstorage/{appId}/…`,
the same as the account's own `/api/webstorage/{appId}/…`).

`hostApi` 3 adds windows of RAST's own window code on the server (RAST AI
works in File Station and the other apps there; `hostApi` 8 limits which):
a session of an account for such a window (`POST /v1/users/{id}/window-sessions`, 12
hours at most, shown in the account's Sessions as "RAST app window on the
server" and in the audit log as `auth.window_session`; `DELETE
/v1/users/{id}/window-sessions/{sessionId}` ends it), and each app's
`window` kind in `/v1/users/{id}/apps`. Signed in with that session at
`localUrl`, `/?window=<appId>` shows that app's window alone, maximized,
with neither the taskbar nor the account's saved windows (nothing of the
desktop is saved from it); the page's `window.__rastWindow` opens it with
parameters (`open`), sends it requests (`request`, `answers`) and tells
its state and text (`state`, `text`). RAST takes changes from its own
address on the server as from its public address.

`hostApi` 4 keeps commands' answers while RAST restarts: a command sent to
`/v1/terminal/run` or `/v1/sandbox/run` with a `runId` (1-64 letters,
digits, `-` and `_`, unique per account) runs to its end in the terminal
helper even when RAST stops meanwhile, and its answer waits there for an
hour: `POST /v1/terminal/run-result` (or `/v1/sandbox/run-result`) with
`{userId, runId, waitSecs}` answers `{state: "done", …}` with the command's
output, `{state: "running"}`, or 409 `refused` with `detail` `unknown_run`.
RAST AI takes its replies up this way after RAST restarts (a deploy run
from RAST AI included). The root helper keeps answers once it runs this
RAST (`sudo systemctl restart rast-terminal` after updating; open Terminal
shells end then); a helper from before answers as it did, without keeping.

`hostApi` 5 adds notifications (`POST /v1/notifications`: a notification
in the Notification Center of one account, some, the administrators or
everyone).

`hostApi` 6 gives a command on `/v1/terminal/run` environment variables
(`env`: `{NAME: value}`, at most 32 names of letters, digits and `_`, 16 KiB
in all) besides its login shell's own, kept out of the command's text,
which `ps` shows every account on the server. RAST AI gives an
administrator's commands their own GitHub sign-in this way (`GH_TOKEN` and
git's credentials). As with `hostApi` 4, the root helper takes them once it
runs this RAST (`sudo systemctl restart rast-terminal`); a helper from
before runs the command without them and answers `envDropped: true`.
Sandbox commands take none (400).

`hostApi` 7 tells each group's shared workspace (`workspace` in `GET
/v1/groups`: its folder, like `/shared/DEVELOPER`, or null). An
administrator turns it on in Control Panel → Groups: the group gets a
shared folder every member reads and writes, first in their File Station.
RAST AI gives such a group a space of its own whose chats every member
shares.

`hostApi` 8 binds and scopes the window sessions of `hostApi` 3. The
request names the window's app (`{"app": "files"}`; 400 without it): File
Station, Mail, Resource Monitor or Activity Logs, which the account may
open now. Control Panel, Terminal, Web Apps, Backup, App Center and
Docker never get one (403). The account must first allow the calling app
to open that app's windows, from its own signed-in session with its
password (and its 2FA code when 2FA is on): Control Panel → Profile → Apps
that open windows as you; until then the answer is 403 with code
`consent_required`. Consent for one app opens no other app. The session
reaches only that app's routes, plus `GET /api/auth/me`, `/api/events`
(that app's events only), `/api/appearance` and `/api/appfiles`; every
other route answers 403. It lasts 12 hours from its start and is never
extended; withdrawing the consent, a change of the account's role, its
access to the app or the calling app ends it at once. Window sessions
opened before `hostApi` 8 end with the upgrade.

`ctx.look(name, {read, show})` keeps something a person chose to see in the
app's window (opened folders, a filter, a zoom) with the window and shows it on
all pages of the account; call what it returns when the person chooses. An
older RAST has no `ctx.look`: use `ctx.look?.(…)`. Boxes, lists, tabs, folded
parts and text fields follow by themselves; see
[REALTIME.md](REALTIME.md#the-live-desktop).

`hostApi` 9 puts a live window on an account's desktop: `POST
/v1/users/{id}/desktop/windows` with `{key, app, source}`. The window
(RAST's built-in `live` window, titled with the app's name) shows the
calling app's own stream at `source`, a path below its `apiPrefix`, so the
person watches work the app does in an app's window on the server (RAST AI
in WordCraft) as it happens. RAST saves it in the account's desktop session
and shows it on the account's open pages at once; a page opened later
(after the person closed the browser) shows it too. One window per `key`
(1-48 letters, digits, `-`, `_`; `{"added": false}` when it is there
already); `app` is an app the account may open now; at most 4 live windows
per desktop (the oldest gives way). The person closes it like any window.

The stream is `text/event-stream`, read with the person's session while the
window shows (a hidden tab closes it) and opened again after a break:

- `status` `{state, text, by, chat, stop, open, input?}`: `state` is `working`,
  `idle`, `done` or `closed`; `text` one line about it; `by` who works
  (the window's title is "<app> · <by>"); `chat` an app to open for where
  the work comes from (`{appId, params}`, the **Open chat** button); `stop`
  a path of the same service to POST to stop the work (the **Stop**
  button, while `working` or `idle`); `open` what the work made, to open in
  the person's own app (`{appId, params, label?}`, e.g. `{"appId":
  "wordcraft", "params": {"path": "/Docs/Report.docx"}}`); `input` a path of
  the same service that takes the person's clicks and keys while the window
  is open (see below; without it the window is for watching).
- `frame` `{jpeg, w, h}`: a picture of the window (base64 JPEG) and the size
  of the space the pointer's points are in.
- `pointer` `{x, y, action, toX?, toY?}`: where the worker pointed, in that
  space; `action` is `move`, `click`, `double`, `right`, `drag` (to `toX`,
  `toY`), `scroll`, `type` or `key`. The window draws the pointer gliding
  there and a ring for clicks.

With `input`, the person works in the window too: a click in the picture
focuses it, and the live window POSTs `{events: [...]}` there (the person's
session, CSRF as usual), in order, one request at a time, pointer moves
folded together. Events, in the `frame` space:

- `{t: "down"|"up"|"move", x, y, b: "left"|"middle"|"right"|"none", n, m}`:
  the mouse (`n` the click count);
- `{t: "wheel", x, y, dx, dy, m}`: wheel turns in pixels;
- `{t: "kd"|"ku", key, code, kc, m, text?}`: a key down or up (the
  browser's `key`, `code` and `keyCode`; `text` the character a key types);
- `{t: "paste", text}`: pasted or composed text (up to 5,000 characters).

`m` is Chrome's modifier bits (Alt 1, Ctrl 2, Meta 4, Shift 8); a Mac's
Command key arrives as Ctrl, the app's shortcut key on the server.

`hostApi` 10 (11: conditions in a batch, saves where the request said)
lets an app package work in the person's own window of an
app, on their desktop, the one they see and edit in (RAST AI in WordCraft,
as an agent drives a running app). `POST /v1/users/{id}/desktop/requests`
with `{app, method, params, page?, window?, waitMs?}` hands one method to
the account's window of `app` (an app the account may open now) on one of
its open desktop pages; the first page to take it runs it, opening the app
when no window of it is open. The answer is `{ok: true, result, page,
window}` or `{ok: false, error, code?}`, where `page` names the desktop page
and `window` the app's window in it: give both with the next request to
stay in that window. `code` is `no_page` (no desktop page of the account is
open; `GET /v1/users/{id}/desktop/pages` gives `{open}`, their count),
`page_gone` (the page closed or loaded again), `window_closed` (the window
named is closed), `timeout` (after `waitMs`, default 120 s, at most 30
minutes) or `busy`. Bodies up to 48 MiB.

The window runs the app's own page command API methods (`ui.*`,
`engine.*`, `document.*`) and its own:

- `rast.state {}`: `{path, name, dirty, holder, saved, active, documents}`,
  the open file (null for a new document), whether it has unsaved changes,
  the files saved for the package since it last asked (`saved`: what the
  app saves while a request runs, or within 3 seconds after, goes beside
  the open file, Home for a new one, with a numbered name if one is taken,
  without a dialog; with `hostApi` 11, into the folder of the path the
  request named, `engine.execute {command: "file.saveAs", params: {path:
  "/Docs/Report.docx"}}`, when that folder is there) and the document in
  front (`active`: `{id, title, dirty}`, from the app's `ui.inspect`);
- `rast.pause {}`: waits until the person paused their own clicks and keys
  in the window for 1.5 seconds (15 seconds at most), then `rast.state`
  with `worked`, the person's clicks and keys since the last `rast.pause`;
- `rast.open {name, bytes, path?, unsaved?, holder?}`: open a document
  (base64 `bytes`), as the file `path` or a new one; `unsaved` keeps the
  window's unsaved mark; `holder` names whose work it is;
- `rast.openFile {path, holder?}`: open one of the person's files;
- `rast.copy {method, params}`: run one of the app's methods that saves
  the document (WordCraft's `file.save`, all of it) and answer `{name,
  bytes}` (base64, 16 MiB at most) in place of saving it among the
  person's files; a window with unsaved changes keeps its unsaved mark;
- `rast.batch {before?, calls, after?}`: up to 60 methods in order, `{before?,
  batch: [{ok, result | error, code?}], after?}`; `calls` stop at the first
  that fails, `after` runs whatever happened. With `hostApi` 11 a call may
  carry `when: {call, path, equals}`: it runs only when the answer of the
  batch's call number `call` (from 0) has `equals` (a string, number,
  boolean or null) at `path` (`undo.0`), and stops the batch otherwise
  (`{ok: false, code: "skipped"}`). The calls of a batch run one after
  another in the page, with only the person's own clicks and keys between
  them.

A desktop page counts as open while its live updates are connected
(`/api/events?page=<id>`); a page in a hidden tab takes a request after one
in view had the chance. The person's clicks and keys in the frame reach
the window as `{kind: "activity"}` messages of RAST's web bridge.

`hostApi` 12 adds video encoders and WebSockets. `GET /v1/hardware` lists
the devices an administrator allowed the app to use (Control Panel →
Hardware, one grant per app and device; the CPU is a device too) and what
each encodes. It answers an empty list while the app has no grant. Labels
are vendor level ("Intel GPU", "NVIDIA GPU", "Video encoder", "CPU"), and the
answer holds no PCI address, node path, driver version or other app's name.
`POST /v1/hardware/leases` with `{kind: "video-encode", userId, codec, width,
height, fps, software?}` leases an encoder for one account's work and answers
`{leaseId, api, codec, element, device, …}`, where `api` is `nvenc`, `vaapi`,
`v4l2` (V4L2 memory-to-memory) or `software`. RAST picks the device: the best
API first, then the least used device, an awake GPU before a sleeping one;
software only when `software` is true (the default) and the CPU is granted.
`kind` is `video-encode` (`render` answers 400 `unsupported_kind`); `codec` is
`h264`, `hevc` or `av1`; `width` and `height` are even, 16 to 4096; `fps` is
1 to 60; any other field answers 400. A lease costs ⌈width × height × fps ÷
(1920 × 1080 × 60)⌉ slots on the device, at least 1. The default slots are
4 for NVENC, 4 for VA-API, 1 for V4L2 and max(1, ⌊cores ÷ 4⌋) for the CPU;
an administrator sets 0 to 32 per device. A GPU whose encoder another
program keeps 90 % busy counts as full. Refusals:

| Status | `code` | When |
| --- | --- | --- |
| 400 | `bad_request`, `unsupported_kind` | a field is missing, unknown or out of range; `kind` is not `video-encode` |
| 403 | `not_granted` | the app may use no device |
| 403 | `no_access` | the account is inactive or may not open the app |
| 404 | `unknown_user` | no such account |
| 409 | `no_encoder` | none of the app's devices confirmed the codec |
| 409 | `full` | every device that could encode it is full |
| 409 | `too_many_leases` | the app holds 32 leases, or 2 for this account |
| 503 | `hardware_pending` | RAST has no probe result yet; `error.retryAfterSecs` is 30 |
| 503 | `unavailable` | the app's server has no running process yet; ask again once it runs |

`DELETE /v1/hardware/leases/{leaseId}` ends a lease (`{ended: true}`; `{ended:
false, reason}` when RAST ended it in the last 10 minutes; 404
`unknown_lease` for any other id, another app's lease included).
`GET /v1/hardware/leases?since=<revision>&waitSecs=<0-60>` lists the app's
leases with a `revision`, and the leases RAST ended in the last 10 minutes
(`ended`, newest first, 64 at most) with their `reason`: `released`,
`revoked` (the grant was taken back), `ended-by-admin`, `access-lost`,
`device-gone` or `server-stopped`. With `since` equal to the current
revision, the answer waits up to `waitSecs` for a change. A lease lasts until
the app ends it or one of these reasons applies; a RAST restart restarts the
app's server and leases start again with it. A lease reserves room on the
device: the app's own server keeps running without device access.

`webSockets` paths take connections from the RAST page at
`wss://<RAST>/api/<prefix>/…`, with no query string and no subprotocol.
Before the upgrade RAST runs the sign-in and access checks of every `/api/`
route and checks that `Origin` is the RAST page, that the account may open
the app, that the app's server runs and that the socket limits hold. The
answers are 400 `bad_request` (a query string), 401 `unauthorized`, 403
`forbidden`, 429 `too_many_sockets` (8 open for an account and app, 32 for
an app, 32 for the server) and 503 `unavailable`. Within 10 seconds the page
sends `{"type": "rast.start", "csrf": "<token>"}`. RAST checks the token and
keeps the message, connects to the app, and sends the page
`{"type": "rast.ready"}`. From then on text and binary messages pass
unchanged in both directions, at most 1 MiB from the page and 8 MiB from the
app, with at most 16 messages in flight each way and byte budgets per socket,
account, app and server. RAST pings both sides every 30 seconds and closes
after 90 seconds without an answer. It closes with these codes:

| Close code | When |
| --- | --- |
| 1008 | one send took over 15 seconds |
| 1009 | a message over its limit |
| 1011 | the app's server is unreachable, took no WebSocket within 10 seconds, or restarted |
| 4401 | the session ended (checked every 60 seconds, and at once on `session.changed`) |
| 4403 | the CSRF token was wrong, or the account lost the app, changed role, name or display name, or has a password change or 2FA enrollment pending (checked every 60 seconds, and at once on `access.changed`, `user.changed` and `settings.changed`) |
| 4408 | no `rast.start` within 10 seconds |

The app receives `GET <path>` with `Upgrade: websocket`, `X-Rast-Token`,
`X-Rast-User` and `X-Rast-Client-Ip`, on `app.sock`; cookies,
`Authorization`, `Origin` and the page's own `X-Rast-*` headers stay with
RAST. The app answers 101 within 10 seconds. Close frames pass through with
their code and reason. RAST's logs hold the app, the account, the close code
and the duration, and no message.

`hostApi` 13 adds sessions, a chunked upload and byte ranges. A session is a
browser that RAST starts for one account of one app, in units of its own. Only
an app whose manifest declares `server.sessions` uses `/v1/sessions`, and only
while an administrator keeps the `sessions` grant switched on in Control Panel
→ Hardware → Apps (off by default; it is separate from the device grants and
goes with the package). The switch's text in Control Panel says what it
allows: the app starts a real Chrome browser on the server for each person and
controls those browsers, their pages and sign-ins. Taking the grant back ends
the app's sessions in the same request.

| Route | Does |
| --- | --- |
| `GET /v1/sessions?since=<revision>&waitSecs=<0-60>` | `{granted, kinds, limits, requirements, revision, sessions, ended}`. With `since` equal to the current `revision` the answer waits up to `waitSecs` for a change. `granted: false` (nothing else) when the grant is off or the manifest declares no sessions. `ended` lists the app's sessions that ended in the last 10 minutes (64 at most, newest first) with `sessionId`, `userId`, `reason`, `endedAt` and, for `exited`, a `detail` |
| `POST /v1/sessions` | starts a session and answers it |
| `GET /v1/sessions/{sessionId}` | the session as `POST` answers it; 404 `unknown_session` (another app's session reads the same as none) |
| `DELETE /v1/sessions/{sessionId}` | `{ended: true}`; `{ended: false, reason}` for a session RAST ended in the last 10 minutes; 404 `unknown_session`. The session's lease ends with it |

An app that declares `server.sessions` reads and stops its own sessions
without the grant too, so after an administrator takes the grant back it
learns the reason (`revoked`) and cleans up. Every other app gets 403
`not_granted` from the routes.

`limits` is `{perAccount, perServer, running, maxWidth, maxHeight, scales}`:
1 session for an account and app, 4 on the server, 3840 × 2160, scales 1,
1.25, 1.5 and 2. `requirements` is `{ready, helper, browser, network,
display, media, audio}`: `helper` is `ok`, `old` (restart
`rast-terminal.service`) or `off`; each other member is `{state: "ok"}` or
`{state: "missing", need?, message}` (`browser` also carries `name` and
`version`, null when the package manager does not know the binary).
`ready` is true when everything but `audio` is `ok`; a session starts without
sound while only `audio` is missing.

`POST /v1/sessions` takes `{kind: "browser", userId, leaseId, width, height,
scale, audio, locale?, timezone?}`; any other field answers 400.

| Field | Rule |
| --- | --- |
| `kind` | `browser` (anything else: 400 `unsupported_kind`) |
| `userId` | an active account that may open the app now |
| `leaseId` | a running `video-encode` lease of this app and account, made while the app's current server process ran, held by no other session. NVENC, VA-API and software leases work; a V4L2 lease answers 409 `lease_unsupported` |
| `width`, `height` | even numbers, 320 to 3840 and 240 to 2160, at most the lease's size |
| `scale` | 1, 1.25, 1.5 or 2 |
| `audio` | true or false; with PulseAudio missing the session starts without sound and answers `audio: false` |
| `locale` | optional, like `en` or `en-US` (default `en-US`) |
| `timezone` | optional, an IANA name the server knows (default the server's) |

The answer comes when all three units run and their sockets exist:

- `sessionId` (`s` and 16 lower-case hex characters, a handle and no
  credential), `kind`, `userId`, `leaseId`, `state` (`running`), `width`,
  `height`, `scale`, `audio`, `startedAt` (Unix milliseconds);
- `encoder` `{api, element}` and `browser` `{name, version}`;
- `peers` `{browserUid, streamUid}`: the users the program expects at the
  other end of each socket, to check with `SO_PEERCRED`;
- `sockets` `{cdp, stream}`: `/run/rast-sessions/<app id>/<sessionId>/cdp/cdp.sock`
  and `…/stream/stream.sock`;
- `folders` `{downloads, uploads, downloadsInBrowser, uploadsInBrowser}`: the
  two folders on disk (`<data dir>/apps/<app id>/sessions/<sessionId>/downloads`
  and `…/uploads`) and the same folders as Chrome sees them
  (`/run/session/downloads`, `/run/session/uploads`), for the file chooser and
  the download events.

What runs, and what each program sees:

- Three units per session, started by the root helper from RAST's own
  templates; a package passes the helper no property. `rast-session-<id>-net`
  runs pasta, `rast-session-<id>-browser` runs RAST's own program
  (`rast session browser`) as the account's browser user, and
  `rast-session-<id>-stream` runs the package's stream program as a stream
  user. All three bind to the app's server unit: when the server stops or
  restarts, its sessions end (`server-stopped`).
- The browser: Chrome or Chromium that RAST found on the server, with its
  sandbox kept on and checked while it runs, in a network namespace of its own
  that reaches the internet and nothing else on the server or its networks
  (see [TERMINAL.md](TERMINAL.md#browser-sessions)). The package chooses no
  flag, policy or path of the browser. The profile is
  `<RAST_APP_DATA>/accounts/<account id>/profile`, owned by the browser user
  and kept between sessions; the package's user reads nothing in it.
- The CDP socket `cdp/cdp.sock`: Chrome's DevTools protocol, relayed by the
  browser program. Only the package's user can open it (the program checks
  the peer's user after each connection), and one client is served at a
  time; the next one that passes the check replaces it. No other unit has it.
- The stream unit: the package's stream program, run as the stream user of its
  slot (4 slots per app), in the server's own network namespace with
  loopback, link-local, multicast and the server's own addresses denied (other
  machines on the server's networks stay reachable, so clients connect) and
  no TCP listening. It sees `/run/session/session.json` (the session's
  settings: size, scale, locale, time zone, sound, the browser, the three
  users; no secret), `/run/session/x11` (Xvfb's socket; connect by path and
  check that the peer is the browser user) and `/run/session/audio` (a FIFO,
  `pcm`, of raw 48 kHz stereo sound) read only, `/run/session/stream` (where it
  creates `stream.sock`, which the package's user reaches) and the package's
  own version folder at `/run/session/package`, read only. Only the leased
  encoder's device nodes are in its `/dev`. Its environment holds only the
  GStreamer variables (`GST_PLUGIN_SYSTEM_PATH_1_0`, `GST_PLUGIN_PATH_1_0`,
  `GST_REGISTRY_1_0`) and, for an NVIDIA lease, `LD_LIBRARY_PATH`; RAST's data,
  `/etc/rast`, `/etc/ssh`, `/etc/cloudflared` and the like are out of sight.
- The folders: `downloads` belongs to the browser user and is writable by the
  package's group; `uploads` belongs to the package's user and the browser
  reads it only. RAST removes both folders, the sockets and the network
  namespace when the session ends; the profile and the users stay.
- Limits per session: the browser unit and the stream unit each get the
  account's memory and cores from Control Panel → Settings → App resources
  (none by default) and no limit on tasks; the net unit has `MemoryMax=256M`. A start needs 3 GiB of available memory, and 2 starts
  run at once.

A session's lease ends with it (reason `session-ended`), and a lease that ends
ends its session. The session ends with the grant (`revoked`), an
administrator (`ended-by-admin`), the account losing the app or being turned
off (`access-lost`, checked every 60 seconds and at once on changes), the
device leaving (`device-gone`), the app's `DELETE` (`stopped`), the server
(`server-stopped`), RAST stopping (`rast-stopped`) or a unit ending by
itself (`exited`, with `detail` `sandbox`, `uplink`, `display` or `crashed`).
RAST asks the helper about the units every 10 seconds while sessions run.

Refusals of `POST /v1/sessions`, in RAST's error shape:

| Status | `code` | When |
| --- | --- | --- |
| 400 | `bad_request` | a field is missing, unknown or out of range |
| 400 | `unsupported_kind` | `kind` is not `browser` |
| 403 | `not_granted` | the app declares no sessions or has no grant |
| 403 | `no_access` | the account is inactive or may not open the app |
| 404 | `unknown_user` | no such account |
| 404 | `unknown_lease` | the app holds no running lease with that id |
| 409 | `session_exists` | the account has a session of this app; `error.sessionId` names it |
| 409 | `too_many_sessions` | 4 sessions run on the server |
| 409 | `lease_in_use` | another session holds the lease |
| 409 | `lease_mismatch` | the lease belongs to another account or server process, or is smaller than the session |
| 409 | `lease_unsupported` | the lease is V4L2 |
| 500 | `internal_error` | RAST could not read its settings |
| 503 | `not_ready` | a requirement is missing; `error.requirements` lists them as `GET` does |
| 503 | `helper_off`, `helper_old` | the root helper is off, or does not serve sessions yet (`sudo systemctl restart rast-terminal.service`) |
| 503 | `low_memory` | less than 3 GiB available |
| 503 | `busy` | 2 starts are in progress; `Retry-After` and `error.retryAfterSecs` are 2 |
| 503 | `unavailable` | the app's server has no running process, or the lease or the grant ended while the session started |
| 503 | `start_failed` | the helper refused or a unit failed; `error.detail` is the helper's code (`disk`, `no_system_uids`, `timeout`, `cancelled`, `profile_unmarked`, `user_conflict`, …). Nothing is left behind |

`no_access` and the other refusals are written to the activity log once a
minute per app, account and code.

The chunked upload puts a file of any size into an account's files, for what
`PUT /v1/files/bytes` (64 MiB) cannot take. Every app may use it, as it may use
`/v1/files/*`; an upload belongs to the app that opened it.

| Route | Does |
| --- | --- |
| `POST /v1/files/upload/init` | `{userId, dir, name, size}` → `{uploadId, name}`. File Station's name rules and the account's quota apply; `name` comes back changed (`file (1).pdf`) when the name is taken. `dir` defaults to `/` |
| `PUT /v1/files/upload/chunk?uploadId=&offset=` | up to 8 MiB of bytes (with `Content-Length`) → `{received}`. 409 `conflict` when `offset` is not the number of bytes received; 413 for a larger chunk or past the quota |
| `POST /v1/files/upload/complete?uploadId=` | → `{entry}`; File Station's open windows update live |
| `DELETE /v1/files/upload?uploadId=` | → `{cancelled: true}`; works after the account was turned off, to clean up |

An app has at most 4 open uploads, and an upload that sits idle for an hour is
dropped.

`POST /v1/files/bytes` takes optional `offset` and `length` (at most 64 MiB per
call). `offset` alone reads to the end of the file (still at most 64 MiB), a
`length` past the end is cut there, and an `offset` past the end answers 416
`range_not_satisfiable`. Every answer carries the file's size in
`X-Rast-File-Size`.

Administrators see sessions in Control Panel → Hardware and end them there;
the app then reads `ended-by-admin`. The activity log records `hardware.session.start`
and `hardware.session.end` (filed under the account), and no entry holds a URL,
a page title or a search. See [API.md](API.md#hardware-admin) and
[TERMINAL.md](TERMINAL.md#browser-sessions).

`hostApi` 14 adds the server's ID and its web apps. `GET /v1/info` gains
`serverId`: the server's own ID, four groups of five characters from
Crockford's base32 (such as `7KQ2M-X9D4R-0BWTF-6HN3C`). RAST makes it once
and keeps it in its database, so it stays the same through restarts and
updates and comes back with a restore of the database. Administrators see it
in Control Panel → System health → Host resources, and `sudo -u rast rast
server-id` prints it. A package's license names the server it is for by this
ID; RAST itself checks no license.

The web apps routes are for an app whose manifest declares `server.webApps`,
while an administrator keeps the Web apps switch on in Control Panel →
Hardware → Apps (off by default; it goes with the package, and taking it back
takes effect at the app's next request). The app then sees every web app on
the server and deploys them as their owners do with Deploy. Web Apps is for
administrators: every web app belongs to one, and a deploy for an owner who
is no longer an active administrator answers 409 `owner_inactive`.

| Route | Does |
| --- | --- |
| `GET /v1/webapps?userId=` | `{apps}`: every web app by name, or those of the account `userId` |
| `GET /v1/webapps/{id}` | `{app, releases}`: the app and its newest 20 releases, newest first |
| `POST /v1/webapps/{id}/deploy` | → `{release}`: starts a deploy as Deploy does (from the app's folder, or the newest commit of its public repository) and answers its number at once; 409 `busy` while the app is being deployed or changed, 409 `folder_gone` when its folder was removed |
| `GET /v1/webapps/{id}/releases/{number}` | `{release}`: how that deploy goes; 404 `unknown_release` |
| `GET /v1/webapps/{id}/folder` | `{fingerprint}`: 64 hex characters that change when the app's folder changes (file names, sizes and times; what a build makes, such as `node_modules` next to a `package.json`, is left out). It is worked out at most once in 10 seconds per app; asking sooner gets the last one. Only apps from a folder in Home or a shared folder have one: 409 `not_a_folder` for a repository or a Server folder, 409 `folder_gone` when the folder was removed, 409 `folder_unreadable` past 50,000 files |

An app is `{id, name, slug, ownerId, owner, source, folder, gitUrl,
gitBranch, onServer, deployed, deploying, stopped, liveRelease, deployedAt,
path, createdAt, updatedAt}`. `source` is `folder` or `git`; `folder` is the
folder as File Station names it, and `gitUrl` and `gitBranch` those of a
repository (each `null` for the other source); `path` is its address on
RAST, `/app/<slug>/`. Its variables, its database and its domains are not
part of it. A release is as the Web Apps window shows it: `number`, `state`
(`building`, `ready`, `staged` or `failed`), `stage`, `kind`, `mode`,
`error`, `files`, `createdBy`, `createdAt`, `finishedAt`, `commit` and
`image`. A deploy the app started shows the app's name as `createdBy`, and the
activity log files it as `webapp.deploy` under the app's owner, naming the app.

Every other app gets 403 `not_granted` from these routes; an id that names no
web app answers 404 `unknown_app`.

A package that deploys an app when its folder changes asks for the
fingerprint now and then and deploys once it changed and then stayed the same
for a while. RAST itself deploys a web app only when someone presses Deploy.

`hostApi` 15 lets the same packages bring the files of apps from Git that RAST
cannot fetch by itself, such as a private repository the package reads with a
key of its own, and make previews of an app (one per pull request, say). The
permission is the same Web apps switch; its text in Control Panel says that
files a package hands over run with that app's variables and database.

| Route | Does |
| --- | --- |
| `PUT /v1/webapps/{id}/handover` | `{on, gitUrl?, branch?, folder?}` → `{app}`. While on, every deploy of the app (Deploy in Web Apps too) waits for this package's files instead of fetching the repository. With `gitUrl` (an `https://` address) and `branch` (`main` when left out) the app comes from that repository from now on, an app from a folder too, whose folder is kept: `{on: false, folder: true}` takes it back there. 409 `not_git` for a folder app without `gitUrl`, `claimed` when another package hands over its files, `is_preview`, `no_folder` |
| `GET /v1/webapps/waiting` | `{waiting: [{app, release, since}]}`: the deploys that wait for this package's files, oldest first. A deploy waits 10 minutes at most, then fails |
| `POST /v1/webapps/{id}/releases/{number}/files?commit=` | The body is a tar archive (gzip-compressed or not, at most 1 GiB as sent) of the repository's files at `commit`, the commit's full name as Git prints it → `{release}`: the deploy goes on with them as with fetched files, and the release keeps `commit`. Or JSON `{"error": "…"}`: the package cannot get them, and the deploy fails with that text. 409 `not_waiting` once the release no longer waits for this package's files; 400 `bad_commit` |
| `POST /v1/webapps/{id}/previews` | `{key, name, branch?, variables?, visibility?}` → `{app}`: a preview of an app from Git at `/app/<slug>-<key>/` (`key`: 1–24 lowercase letters, digits or hyphens), with the app's build, start and health check settings and this package handing over its files. It gets the app's variables only with `variables: true`, and never its database, its domains, its tests or its command before it goes live (with the variables they would reach the app's database with unmerged code); it opens to people signed in to RAST (`auth`) unless `visibility` is `public` or `private`. The same key again answers the same preview. 409 `not_git`, `is_preview`, `slug_taken`, `too_many` (10 previews per app) |
| `DELETE /v1/webapps/{id}` | `{deleted: true}`: removes a preview this package made, as Delete in Web Apps does; 403 `not_yours` for any other app, 409 `busy` while it is being deployed |

An app also has `visibility`, `filesFrom` (the app id of the package that
hands over its files), `previewOf` (the app a preview previews) and `madeBy`
(the package that made a preview); each is `null` when it does not apply.
The archive is unpacked with care: a path that leads outside the app fails
the deploy, links that lead outside are left out, and so are devices, pipes
and hard links; 400,000 files and 4 GiB unpacked at most. Deleting an app in
Web Apps deletes its previews too, and its **Settings** names the package
that hands over the files, with **Fetch it myself** to stop that (a package
that is gone, say). The activity log files `webapp.handover`,
`webapp.preview` and `webapp.delete` under the app's owner, naming the
package.

`hostApi` 16 adds the app engine: a package makes and runs web apps of its own
through RAST, or takes over those that Web Apps runs. The routes are for an app
whose manifest declares `server.engine`, while an administrator keeps the
**Run web apps** switch on in Control Panel → Hardware → Apps (off by default,
a switch of its own next to Web apps; it goes with the package, and taking it
back takes effect at the app's next request). Its web apps keep running as they
are when the switch is turned off or the package is uninstalled.

The switch hands the package the web apps: it may take over those Web Apps
runs, with their variables, give an app a database that is on the server's
MySQL already, as an administrator can in Web Apps, and read any folder in an
administrator's Home or a shared folder they may open, to make an app of it. Server folders stay with
administrators: root reads them, so a package names none, and an app of one
that an administrator made in Web Apps keeps its folder when a package adopts
it.

RAST does each step and the package decides which steps, when, and what
happens when one does not work. An app has releases. A release gets its files,
may be built and tested, is started next to the live one (or is pages, which
RAST serves itself), and goes live:

| Route | Does |
| --- | --- |
| `GET /v1/engine/apps` | `{apps}`: the web apps this package runs |
| `GET /v1/engine/adoptable` | `{apps}`: those it may take over: the ones Web Apps runs, and those of a package that is no longer installed |
| `POST /v1/engine/apps` | `{name, ownerId, slug?, visibility?, folder?, gitUrl?, gitBranch?}` → `{app}`: a new web app at `/app/<slug>/`. Its owner is an active administrator (400 `bad_owner`); `folder` is one in Home or a shared folder the owner may read (403 `server_folder` for a Server folder). Without `folder` and `gitUrl` the package sends the files |
| `GET /v1/engine/apps/{id}` | `{app, releases, domains, now}`: the app, its newest 30 releases and its domains; `now` from `hostApi` 17, see below |
| `PATCH /v1/engine/apps/{id}` | `{name?, slug?, visibility?, folder?, gitUrl?, gitBranch?}` → `{app}`; 409 `slug_taken`. A new `folder` is one in Home or a shared folder (403 `server_folder`); the app's own folder stays, also a Server folder an administrator chose in Web Apps |
| `DELETE /v1/engine/apps/{id}` | `{deleted: true}`: its containers, releases, images, data, domains and database users go; its databases stay |
| `POST /v1/engine/apps/{id}/adopt` | `{by?}` → `{app, settings, variables}`: the package runs the app from now on, and what is live stays. `settings` and `variables` are those Web Apps has for it, for the package to keep; `by` is the administrator who asked. 409 `run_by_other` while another installed package runs it |
| `POST /v1/engine/apps/{id}/stop` | `{app}`: its address says it is stopped, and its containers stop |
| `POST /v1/engine/apps/{id}/live` | `{release, others?}` → `{app}`: people get this release from now on. `others: "keep"` leaves the other releases running, for going back quickly: send it again without `others` once this one proved itself. The others then stop, except a staged one, and this one also starts again with the server. 409 `not_ready` before it ran or its pages were found, `not_running`, `failed`, `no_files` |
| `GET /v1/engine/apps/{id}/folder` | `{fingerprint}`, as from `/v1/webapps/{id}/folder` |
| `GET /v1/engine/apps/{id}/env` | (`hostApi` 17) `{given, files}`: the variables RAST adds for the live release's database, and the project's `.env` files, as Web Apps shows them |
| `GET /v1/engine/apps/{id}/disk` | (`hostApi` 17) `{bytes}`: what its releases and its data use; (`hostApi` 24) `images`: what the images made for it take, each layer once, or `null` while RAST cannot tell |
| `GET /v1/engine/mysql?ownerId=` | the MySQL servers an app of this administrator may use, with their databases |
| `POST /v1/engine/apps/{id}/domains` | `{domain, record?}` → `{app, domains}`: adds a domain and checks it; `record: true` makes its DNS record too when RAST has a Cloudflare token (`recordMade`, or `recordError`) |
| `POST /v1/engine/apps/{id}/domains/{domain}/check` | `{app, domains}` after a new check |
| `POST /v1/engine/apps/{id}/domains/{domain}/record` | (`hostApi` 17) `{app, domains, recordMade}`: makes the DNS record of a domain the app has already, at Cloudflare. 404 `unknown_domain`, 409 `no_token` while RAST has no Cloudflare token |
| `DELETE /v1/engine/apps/{id}/domains/{domain}` | `{app, domains}` |
| `POST /v1/engine/apps/{id}/releases` | `{by?, commit?, kind?}` → `{release}`: a new release, `building` and without files. `by` is who it shows as made by (the package's name when left out) |
| `GET /v1/engine/apps/{id}/releases/{n}` | `{release}` |
| `DELETE /v1/engine/apps/{id}/releases/{n}` | `{release}`: its container stops and its files and images go; its log stays. 409 `is_live` |
| `PUT /v1/engine/apps/{id}/releases/{n}/files?commit=` | The body is a tar archive (gzip-compressed or not, at most 1 GiB as sent) → `{ok, release}`. 400 `bad_archive` for one that leads outside the release, 409 `has_files` |
| `POST /v1/engine/apps/{id}/releases/{n}/files` | `{from: "folder" \| "git", gitUrl?, gitBranch?}` → `{ok, release, error?}`: RAST copies the app's folder, or fetches a public repository. 409 `no_folder`, `no_repository` |
| `GET /v1/engine/apps/{id}/releases/{n}/files` | its files as a tar.gz, without what a build makes (such as `node_modules`), at most 512 MiB. A link goes in as a link; RAST follows none, also when the running release changes its files meanwhile. `?small=<bytes>` (`hostApi` 17): larger files are there but empty, for telling what a project is without fetching its pictures and videos |
| `POST /v1/engine/apps/{id}/releases/{n}/image` | `{ok, release, error?}`: builds its image from its `Dockerfile` |
| `POST /v1/engine/apps/{id}/releases/{n}/build` | `{command, image?, env?, database?, tests?}` → `{ok, release, error?}`: runs `command` once in its folder; what it prints goes to its log |
| `POST /v1/engine/apps/{id}/releases/{n}/run` | `{command, image?, env?, database?, persist?, health?}` → `{ok, release, error?}`: starts it next to the live one and waits until it answers, at `health` or with anything at `/`. `persist` names paths kept in `/data` between releases. At most 4 releases of an app run at once (409 `too_many_running`) |
| `POST /v1/engine/apps/{id}/releases/{n}/pages` | `{publicDir?}` → `{ok, release, error?}`: it is pages, served from that folder of it (found as Web Apps finds it when left out) |
| `POST /v1/engine/apps/{id}/releases/{n}/check` | `{path?}` → `{running, healthy, status}`: asks the running release once |
| `POST /v1/engine/apps/{id}/releases/{n}/exec` | `{command, snapshot?, log?}` → `{ok, output, release}`: runs a command in the running release, after keeping a copy of `/data` with `snapshot: true`. Its output goes to the log unless `log` is `false` |
| `POST /v1/engine/apps/{id}/releases/{n}/stage` | `{release}`: it waits at its staging address; the one staged before it stops |
| `POST /v1/engine/apps/{id}/releases/{n}/stop` | `{release}`: its container stops; 409 `is_live` |
| `POST /v1/engine/apps/{id}/releases/{n}/fail` | `{error}` → `{release}`: it failed, for that reason, and its container stops; 409 `is_live` |
| `GET`, `POST /v1/engine/apps/{id}/releases/{n}/log` | its log as text; `{text}` adds lines of the package's own |
| `GET /v1/engine/apps/{id}/releases/{n}/output?lines=` | `{lines}`: what its container printed last |

Apps and releases are as in `hostApi` 14, and an app also has `runBy`: the app
id of the package that runs it, `null` for Web Apps. An app without a folder
and a repository has the `source` `package`. A step that ran and did not work
answers 200 with `ok: false` and the reason; the release stays `building`
until the package says `fail` or goes on with it. One step at a time changes
an app: another one meanwhile gets 409 `busy`. A step goes on to its end when
the package stops waiting for the answer; the release then tells how it went.
A restart of RAST fails the releases that were being made. RAST removes no
release by itself: the package removes those it no longer needs.

`env` is what the app gets: RAST keeps none of it, so the package gives it at
each `run`. With `database: {server, name?}` (`server` is `account`, the
owner's own MySQL, or `server`, the one of the server) RAST makes the database
and a user that may use only it, and adds the connection's variables where
`env` has none of those names; `${NAME}` in `env` is filled in from them.
`image` is empty for RAST's own image with App Center's runtimes,
`dockerfile` after `image`, or one of the language images Web Apps knows.

`now` (`hostApi` 17) is what RAST knows of the app as it runs: `running`
(whether the live release is there to answer; `null` while nothing is live or
the app is stopped), `previewUrl` and `stagingUrl` (where RAST shows
administrators the live and the staged release, also in a frame of the
package's window; `null` without one), `base` and `baseUrl` (the app's name
under the server's base domain, `{domain, state, taken}`, and its address once
it opens the app) and `database` (the live release's, `{server, name, user}`).
From `hostApi` 17 a release's log also keeps what it said before its build:
where its files came from and the package's own lines.

Web Apps shows an app that a package runs, names the package and leaves
changing it to the package: deploying, its settings, variables and domains
answer 409 there and at the `/v1/webapps` routes (`engine_app`). An
administrator can take the app back in Web Apps: it stays online, releases
that were being made fail, and Web Apps goes on with the settings and
variables it has for it. The activity log files `webapp.create`,
`webapp.adopt`, `webapp.deploy`, `webapp.stop`, `webapp.delete` and
`webapp.domain.…` under the app's owner, naming the package, and
`webapp.take_back` under the administrator.

`hostApi` 18 tells packages about RAST's own alerts, the ones Control Panel →
Alerts sets (disks, CPU, memory and containers), for a package that passes
them on, such as to a chat. `GET /v1/alerts?after=<seq>` answers

```json
{
  "epoch": 1797571200000,
  "seq": 42,
  "enabled": true,
  "active": [{ "key": "disk:/", "title": "Disk / is 96% full", "severity": "error", "since": 1797572404000, "notified": true }],
  "events": [{ "seq": 42, "key": "disk:/", "kind": "firing", "severity": "error", "title": "Disk / is 96% full", "body": "4.0 GB free of 100 GB.", "at": 1797572404000 }]
}
```

`active` are the alerts on now; `events` the ones that started (`firing`) or
ended (`resolved`) after the event numbered `after`: every event RAST keeps
(the last 200) without it. A package asks again with the `seq` it was given.
The numbers start over when RAST starts again, and `epoch` (when it started,
in milliseconds) changes then. RAST checks the rules every 30 seconds; tests
from Control Panel are not events. Every package's server may ask.

`hostApi` 19 adds the **Web App Catalog** to the app engine (`app.server.engine`
with the `engine` grant) so packages such as RAST Deploy can offer curated
one-click web app templates (9Router, WordPress, Ghost, Matomo, n8n, Open
WebUI, PocketBase, Vaultwarden, Flowise, Directus, Strapi, Uptime Kuma and
Gitea) that run inside RAST's sandboxed Web Apps engine (non-root, `/data`
persistence, RAST domains/HTTPS, and optional RAST-managed MySQL over
`/run/mysqld/mysqld.sock`):

- `GET /v1/engine/catalog` → `{templates: […]}`: every compiled-in template
  with its metadata, visible and secret fields, database requirement,
  recommended memory limit, health/open paths, notes and Dockerfile preview.
- `GET /v1/engine/catalog/{id}` → `{template}` (404 `unknown_template`).
- `POST /v1/engine/apps/{id}/releases/{n}/template` with
  `{template, values?, baseUrl?}` → validates `values`, generates server-side
  secrets, unpacks the template's `Dockerfile` and helper files into release
  `n`, and returns `{ok, release, template, image: "dockerfile", env,
  secretKeys, database, healthPath, memoryMb, openPath, notes}` ready for the
  regular `image` → `run` → `live` engine steps.

`hostApi` 20 tells an app of RAST Pro whether a license opens it:
`GET /v1/pro/license` → `{open}`. RAST asks the installed RAST Pro for the app
that asks, and never for another one. Without RAST Pro the answer is
`{"open": false}`; while RAST Pro does not answer (it is starting, or knows no
such app) it is 503 `unavailable`. The app's own server program enforces the
answer: it asks before it serves something, and again from time to time.

`hostApi` 22 lets RAST Remote's server bring people onto an account's desktop
while no page of the account is open (`/v1/users/{id}/visits`,
`/v1/visits/keep`, `/v1/visits/{id}`): only for accounts that allowed it with
their password (docs/API.md, *Visits*).

`hostApi` 23 lets it ask for a visit with the same access as the account
(`same: true`), for accounts that allowed that too; `GET /v1/users/{id}/visits`
says so in `same`.

`hostApi` 24 lets the app engine build a project in any language: RAST looks at
it with [Railpack](https://railpack.com) and builds images with a BuildKit of
its own, so nothing has to be installed for a language, and Docker needs no
`buildx`.

| Route | Does |
| --- | --- |
| `POST /v1/engine/apps/{id}/releases/{n}/plan` | `{root?, config?, versions?}` → `{ok, release, plan, info, said, error?}`: what the release's files are and how they are built and started. `root` is a folder of the project; `config` is Railpack's configuration, as an object, instead of the project's own `railpack.json`, which is read while nothing is sent; `versions` are the versions the app was built with before (`node@26`), which stay where the project asks for none. `plan` and `info` are what `railpack prepare` writes, `said` is what it prints. The look runs apart: as nobody, without rights, with the project read-only |
| `POST /v1/engine/apps/{id}/releases/{n}/image` | with `{dockerfile, ignore?, root?, target?, env?, database?, output?}` → `{ok, release, error?, publicDir?}`: builds from that text instead of the `Dockerfile` in the files, with `root` as its context and the paths in `ignore` left out. `output`: `image` (the default) for `run` with `image: "dockerfile"`, `files` when the last stage is files to serve (`pages` takes the answer's `publicDir`), `nothing` for a stage that only has to work, such as the tests in `target` |
| `GET /v1/engine/runtimes` | `{items: [{id, version}]}`: App Center's runtimes (`nodejs`, `php`, …), which build and run an app without an image of its own: a package that moves such an app to an image sends their versions with the first `plan` |
| `POST /v1/engine/apps/{id}/releases/{n}/cancel` | `{stopping}`: stops the build, and the request that waits for it answers `ok: false`; `false` when none runs |

The variables of a build are in one secret file, `/run/secrets/variables`, of
lines `export NAME='value'`, for the steps that ask for it with
`RUN --mount=type=secret,id=variables`: they are in no layer, no history and no
log. Cache mounts are kept apart for each app. A build may take 30 minutes and
waits as long for its turn; one that nobody waits for anymore stops.

`run` finds an app that listens on another port than `$PORT`: RAST sees in its
container where it listens, asks it there and names that `port` in the answer.
An app that listens on 127.0.0.1 alone is told so in `error`. From then on the
package sends `port` with each `run` of that release.

`hostApi` 25 lets an app have more than one server:

| Route | Does |
| --- | --- |
| `POST /v1/engine/apps/{id}/releases/{n}/programs` | `{items: [{name, command}], env?, limits?}` → `{ok, release, error?, program?}`: these are the app's background programs from now on, such as a queue worker or a scheduler: at most 8, each with a name of lower-case letters, digits and hyphens. They run beside the release's server, which has to run already, in containers like its own: with its image, its files, `/data` and its database, and with the variables and limits that are sent. Nobody reaches them from outside. Those of any other release stop first, as two of different code would take the same work. They have to stay up for five seconds; when one does not, all of them stop, `program` names it and `error` has what it printed last |
| `GET /v1/engine/apps/{id}/releases/{n}/programs` | `{items: [{name, running, restarts, code}]}`: how they do. Docker starts one that ends again; `restarts` counts that, `code` is what it ended with the last time |
| `GET /v1/engine/apps/{id}/releases/{n}/output?program=` | what one of them printed last |

`now.programs` of an app names those of its live release. They stop and go
with their release: `live`, `stop`, `fail` and removing the release take them
along.

`exec` takes `apart: true` for a command at set times: the app may be deployed
while it runs, and it ends with the release it runs in. `minutes` (at most
360) is how long it may take, 10 without it.

`run` takes two more words. `background: true` is for an app without pages,
such as a bot: it is well when it keeps running for ten seconds, `check` says
whether it runs, and its address says that it works in the background.
`pages: {dir, paths?, without?}` puts pages before the server: `dir` is their
folder in the release's files (the `publicDir` that `image` with
`output: "files"` answers, or one of the project). A request goes to the server
when it is not a plain `GET`, when it opens a WebSocket, or when it is under
one of `paths` (`/api`); then to a file of the pages; then, when a browser
opens a page, to the pages' `index.html`; and else to the server. `without`
names those of `paths` that the server does not know of: with `/api` there, it
is asked for `/users` when a page asks for `/api/users`.

`hostApi` 26 runs what an app needs beside it, such as its database, for as
long as the app does and whichever release is live. RAST knows none of them:
the package says which image, with what, and how to ask whether it is ready.

| Route | Does |
| --- | --- |
| `PUT /v1/engine/apps/{id}/services/{name}` | `{image, command?, env?, data?, ready?, limits?, release?}` → `{ok, made?, error?}`: `image` is a public one (`postgres:18`), `command` its words when they are not the image's own, `data` the folder in the container that is kept, `ready` a command that works in it once it is ready. Answers then, after at most three minutes, or says in `error` why it is not up, with what it printed last. The same again changes nothing (`made: false`); something else takes its place with the data that is there, and the one before comes back when the new one does not get ready. `release` is the one that waits for it: its step is `database` then |
| `GET /v1/engine/apps/{id}/services` | `{items: [{name, image, running, restarts, code, bytes}]}`: `bytes` is what its data takes |
| `DELETE /v1/engine/apps/{id}/services/{name}?data=` | `{ok}`: it ends; with `data=true` what it kept goes too |
| `GET /v1/engine/apps/{id}/services/{name}/output?lines=` | `{lines}`: what it printed last |
| `POST /v1/engine/apps/{id}/services/{name}/exec` | `{command, minutes?}` → `{ok, output}`: a command in it |
| `POST /v1/engine/apps/{id}/services/{name}/save` | `{userId, dir, name, command, minutes?}` → `{ok, entry, output}`: a copy of what it has. `command` writes it to the file `$RAST_FILE`, which goes into the account's files as `name` in `dir`, with a number when that name is taken; the account's quota and the size of uploads apply. `ok: false` when the command did not work or wrote no file |
| `POST /v1/engine/apps/{id}/services/{name}/load` | `{userId, path, command, minutes?}` → `{ok, output}`: `command` finds the account's file in `$RAST_FILE` |

The app's server and its background programs find it by its `name`
(`postgres:5432`) in a network of the app's own; no other app does, and it has
no way out to the internet. It runs as RAST's account without capabilities. A
program of the app that started before its first service finds it once it is
started again, so a package starts what the app needs before `run`. `stop`
ends it with the app, deleting the app deletes it with its data, and a server
that starts again brings it back. Builds do not reach it. A window opens a
shell in it as it does in the app, at
`/api/studio/projects/{id}/terminal?service={name}` ([API.md](API.md)).

`hostApi` 21 lets an app have a page for people without an account
(`app.guests`, see "A page for people without an account").

## Window SDK v1

Before importing the window module, the desktop sets
`globalThis.__RAST_SDK__` to RAST's own `api`, `components`, `dom`,
`format`, `icons`, `realtime` and `ui` modules (`frontend/src/core/sdk.ts`).
`frontend/src/core/sdk-v1.json` pins what each exports; a test fails when
one disappears.

`ui.pickFiles(ctx, {multiple?, accept?, title?, confirmLabel?, startPath?})`
opens the file dialog: File Station in a window over the app's. The person
browses their RAST files and chooses one file, or several with `multiple`.
`accept` filters like a file input's (`.pdf`, `image/*`; a string or a list of
strings; the dialog also offers every file), `title` replaces its heading
("Choose a file", "Choose files") and `confirmLabel` its button ("Choose"). It
starts at `startPath`, or where the app last chose something. It resolves with
`{path, name, size}` for each file chosen (size in bytes), or `[]` when the
person closes it. It hands over no bytes: the app's server reads a chosen file
with the host API (`POST /v1/files/bytes`, with `offset` and `length` from
`hostApi` 13 for large files).

Added after RAST 0.13.1 (an app for older versions checks for them first:
`if (sdk.ui.pickFolder)`):

- `ui.pickFolder(ctx, {title?, confirmLabel?, startPath?, writable?, allows?})`
  is the same dialog for a folder. It resolves with the folder's path, or
  `null` when the person closes it. `writable` asks for a folder the account
  can change, and `allows(path)` says which folders the app can use.
- `ui.pickSave(ctx, {name, title?, confirmLabel?, startPath?, allows?})` asks
  where to save a file. It resolves with the whole path, after the person
  agreed to replace a file that is there, or `null`.
- `ui.pickUploads(ctx, {multiple?, accept?, title?, confirmLabel?, startPath?})`
  is for files the app uploads itself. The dialog also takes files of the
  computer the person is using ("From this computer", or dropped on it), and
  it resolves with `File` objects, or `[]`.

A window that takes files dropped from the computer (`dragover` with `"Files"`
among the types, then `drop`) also takes files dragged out of File Station: they
arrive in the same events, as `File` objects with their contents. A web page
window opens a dropped document that is in its `opens`.

### Keys

The desktop has keyboard shortcuts (Ctrl+Shift+P, Ctrl+Space, Alt+Shift+arrows
and others) and hears of a key before the window does. An app with keys of its
own, such as a code editor with a command palette, marks the element that holds
its window with `data-keys="own"` (RAST 0.15.2 or newer; earlier versions ignore
it). A key pressed there goes to the app first. Calling `preventDefault()` or
`stopPropagation()` keeps it; any other key is the desktop's as before, so
Alt+Tab still switches windows. With nothing focused the key belongs to the
window in front: listen on `document` for keys whose target is the page's body.
A terminal (`.xterm`) keeps the rules every terminal in RAST has.

### Acting for somebody else

An app that carries out what a person at another screen does (a visitor on the
desktop, say) sends the events with `dom.carryOut(target, event)` instead of
`target.dispatchEvent(event)` (RAST 0.16.0 or newer). A page can tell an event
of a program from one of a person, and the desktop passes on only what persons
do: with `carryOut` the account's other devices follow such a click or text as
well. `dom.byPerson(event)` says whether an event is a person's.

### Links

A link to a website in an app's window is an ordinary one, `<a href="https://…"
target="_blank" rel="noopener">` or `window.open(url, "_blank", "noopener")`.
The desktop opens it in the web browser among the account's apps (RAST
Browser), or in a new tab of the browser RAST is open in when the account has
none (RAST 0.15.2 or newer; earlier versions always do the latter). An app does
nothing for that, and:

- keeps a click for itself with `preventDefault()`, as ever;
- marks a link with `data-browser="own"` when it is for the person's own
  browser. A click with a modifier key is, too, as are RAST's own addresses
  (they need the sign-in there), those of a private network
  (`192.168.1.1`, `nas.local`), and pages to sign in or to manage an account
  (`/login`, `/oauth/authorize`, `/settings/keys`, `accounts.google.com`),
  which the desktop knows by their address: an app marks others itself;
- gets no window back from `window.open` with `noopener`, so an app that wants
  one leaves that out and gets a tab of the person's own browser.

A web browser is an app whose window says `"opens": ["web", "localhost"]`, or
one of the two. Its window opens with the parameters `{ url }`. One that is open
comes forward and gets `{ url }` through `ctx.onReopen(callback)`, which such an
app therefore registers while it mounts. An app that draws its pages at
[web addresses of its own](#web-addresses-of-an-apps-own) gets links once an
administrator chose all of them, where RAST is open at the address that may
show them.

### Widgets

A widget named in `window.widgets` is mounted from the same window module:

```js
export default {
  mount(ctx, sdk) { /* the window */ },
  widgets: {
    orders: {
      mount(ctx, sdk) {
        ctx.body.textContent = "3 new orders";
        ctx.setFooter("Updated just now");
        return { destroy() {} };
      },
    },
  },
};
```

The desktop draws the card, its title bar (app icon, title, Open and Remove
buttons) and lets people move it; `ctx` gives the widget its content area
`body`, `api` and `realtime`, `setStatus(status)` for the pill next to the
title (`"loading"`, `"live"`, `"stale"`, `"unavailable"`, `"denied"`,
`"error"` or `null`), `setFooter(text)`, `openApp(params?)` to open the app's
window, and `onDispose(callback)`. `mount` may return `{ destroy() }`, called
when the widget leaves the desktop. Keep widgets small: a card is about 280 by
200 pixels.

### Tabs on a web app's page

A tab named in `window.webAppTabs` is mounted from the same window module, each
time someone opens it:

```js
export default {
  mount(ctx, sdk) { /* the window */ },
  webAppTabs: {
    backups: {
      async mount(ctx, sdk) {
        const runs = await ctx.api.get(`/api/backups/apps/${ctx.webApp.id}`);
        ctx.root.textContent = `${runs.length} backups of ${ctx.webApp.name}`;
        return { destroy() {} };
      },
    },
  },
};
```

Web Apps draws the page, its header and the tab strip; `ctx` gives the tab
`webApp` (`{ id, name }`: the id is the one the host API's `/v1/webapps`
uses), its content area `root` (the page scrolls it, with Web Apps'
padding), `api`, `toast`, `openApp(id, params?)` and `onDispose(callback)`.
`mount` may return `{ destroy() }`, called when the tab closes: another tab,
another web app, or the window closing. While `mount` runs the tab says it
is opening; when it throws, the tab says so with a Try again button. The
window module's styles are loaded before `mount`, as for the window.

What the tab shows and does is the app's, through the app's own API: Web
Apps passes nothing else and adds no rights. Keep anything a tab must not do
for some accounts behind the app's server, which sees who asks (the
`X-Rast-User` header); a check in the module's code is no protection, since
anyone can change it in the browser.

`frontend/scripts/build-app.mjs <entry.ts> <out dir>` bundles a window
(`app.js` + `app.css`), pointing imports of those core modules at the SDK.

## RAST AI

RAST AI's source lives in the package repository
(<https://github.com/Enricko/rast-packages/tree/main/apps/ai-agent>): a Rust
crate built against a pinned RAST commit (RAST's library gives it accounts,
the audit log, the sandbox and the host API) and a window built with
`frontend/scripts/build-app.mjs` from a RAST checkout. Its workflow there
releases `ai-agent-v<version>`; the catalog takes RAST AI's versions from
`packages.ai-agent.releaseRepos` (newest home first). RAST hands `/api/ai/*`
to the package's server while it runs; on its first start the package takes
RAST AI data an older RAST kept (`apphost::migrate`).
