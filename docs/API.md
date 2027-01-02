# RAST HTTP API

Base path: `/api`. All bodies are JSON (`Content-Type: application/json`) unless
noted. Timestamps are Unix epoch **milliseconds**.

## Authentication

1. `POST /api/auth/login` with `{"username","password"}` sets the session cookie
   (`rast_session`, HttpOnly) and returns the user plus a CSRF token.
2. Every subsequent request sends the cookie. Every **mutating** request
   (`POST`, `PUT`, `PATCH`, `DELETE`) must also send `X-CSRF-Token` with the
   token from the login response or `GET /api/auth/me`.
3. `POST /api/auth/logout` revokes the session.

Responses use this error shape and never leak internals:

```json
{"error": {"code": "forbidden", "message": "administrator role required"}}
```

| Status | Meaning |
| --- | --- |
| 400 | validation error |
| 401 | not authenticated / session expired |
| 403 | authenticated but not allowed (or CSRF mismatch) |
| 404 | object not found **or** not visible to this user |
| 409 | conflict (name exists, job cancelled); `changed`: the file is no longer the one a save began from |
| 413 | upload too large |
| 429 | rate limited / name locked from this address (`Retry-After` header) |
| 503 | subsystem unavailable (e.g. Docker worker down) |

Paged responses: `{"items": [...], "page": 1, "perPage": 25, "total": 137}`.
All list endpoints accept `page` and `perPage` (bounded server-side).

## Public endpoints

| Method | Path | Description |
| --- | --- | --- |
| GET | `/healthz` | liveness for proxies (`ok`) |
| GET | `/api/bootstrap` | `{product, description, version, setupRequired, setupTokenRequired, registrationEnabled, maxUploadBytes, sessionTtlHours, serverTime}` |
| GET | `/api/setup/status` | `{setupRequired, tokenRequired, version}` |
| POST | `/api/setup` | `{token?, username, password, displayName?}` — creates the first admin, one-shot, disabled once an admin exists |
| POST | `/api/auth/login` | `{username, password}` → `{user, csrfToken, expiresAt}` |

`user` object (everywhere):

```json
{"id":1,"username":"admin","displayName":"Administrator","role":"admin|user",
 "active":true,"quotaBytes":10737418240,"usedBytes":0,"mustChangePassword":false,
 "createdAt":1700000000000,"updatedAt":1700000000000,"lastLoginAt":null}
```

## Session & profile

| Method | Path | Body / Notes |
| --- | --- | --- |
| GET | `/api/auth/me` | `{user, csrfToken, sessionExpiresAt, features:{docker,apps,backup,monitor,activityLogs,fileStation}, serverTime}` |
| POST | `/api/auth/logout` | clears cookie |
| POST | `/api/auth/password` | `{currentPassword, newPassword}`; revokes other sessions; 403 when the current password is wrong |
| GET | `/api/auth/sessions` | own sessions `{id, ip, userAgent, createdAt, lastSeenAt, expiresAt, current}` |
| DELETE | `/api/auth/sessions/{id}` | revoke one session |
| DELETE | `/api/auth/sessions` | revoke all other sessions |
| GET | `/api/auth/window-consents` | `{consents:[{caller, callerName, app, appName, createdAt}], callers, apps}`: which app (RAST AI is `agent`) may open which app's windows on the server as this account (host API 8) |
| POST | `/api/auth/window-consents` | `{caller, app, password, code}`: allow it; `app` is `files`, `mail`, `monitor` or `logs` (others 400); needs the current password, and a 6-digit or recovery `code` when 2FA is on (403 otherwise, as for the 2FA step-ups) |
| DELETE | `/api/auth/window-consents/{caller}/{app}` | withdraw it; the window sessions it allowed end at once |

A window session (an app's window on the server, host API 8) reaches its
own app's routes plus `GET /api/auth/me` (with `window: true` and
`windowApp`), `/api/events` (that app's events only), `/api/appearance`
and `/api/appfiles`; every other route answers `403 this window's session
reaches only its own app`. It lasts 12 hours from its start and is never
extended.

### Visits

An account can let somebody work on its own desktop from their browser
(`src/auth/visit.rs`), for as long as whoever made the visit says so: a page of
the account, or an app that the account allowed to. RAST Remote uses this.

| Method | Path | Body / Notes |
| --- | --- | --- |
| GET | `/api/visits` | `{visits:[{id, name, device, full, same, since, entered}], apps}` (`apps`: those that may let people in while no page of the account is open); somebody who visits gets `{you:{name, host}}` |
| POST | `/api/visits` | `{name, device?, full?}` → `{id, ticket}`; at most 6 visits at a time (409) |
| POST | `/api/visits/{id}/keep` | the visit goes on; without it for 90 seconds it ends |
| DELETE | `/api/visits/{id}` | ends it at once |
| POST | `/api/visit/enter` | `{ticket}`, no session needed: signs this browser in to the desktop → `{host}`. A ticket works once, within a minute (403); 409 on the account's own browser |
| POST | `/api/visit/leave` | ends the visit of this browser → `{home}`: whether its own sign-in is back |

The browser gets a session of the visit. Its own sign-in waits in the cookie
`rast_session_home`, which only the two routes above see. The session ends with
the visit: ended by the account, 90 seconds after its maker said last that it
goes on, together with the sign-in that made it, after 12 hours, when the
visitor's browser asked for nothing for 10 minutes, or when RAST restarts.

An app's server makes visits too (`hostApi` 22, RAST Remote only), once the
account allowed it with its password and 2FA code: `POST
/api/auth/window-consents` with `{caller: "remote", app: "visits", password,
code?}`. Whom it lets in is then the app's to decide, also while the account's
own pages are closed. Taking it back (`DELETE
/api/auth/window-consents/remote/visits`) signs those visitors out at once, and
so does a new password.

**The same access as the account** (`same`, `hostApi` 23): only an app may ask
for such a visit, and only once the account allowed that by itself, with its
password and 2FA code (`app: "visits-same"`, which includes `visits`; taking
either back signs these visitors out). The visitor then has what the account
has: every app, its notifications, all jobs, and on an administrator's desktop
the server, with users, settings, Docker, backups and a root Terminal. Give it
to nobody you would not give the account to. These stay the account's own, also
then (`visit::allows`): `/api/auth/*` but `me` and `logout`, `/api/visits`, the
account's own entry in `/api/users`, `/api/appguests`, and RAST Remote. That
keeps the visit's end in the account's hand; it is no wall against an
administrator's rights, with which somebody can make an account of their own.

What follows is about visits without it.

A visitor reaches the account's files, with File Station, Notepad, WordCraft
and PdfCraft, and the Resource Monitor. A `full` visit also opens the
account's other apps; on an administrator's desktop these are Mail, VS Code,
RAST Code, RAST Circuit Studio and RAST Browser. VS Code and RAST Code have a
terminal: it runs in the account's own container, with its files and network,
and programs started there go on after the visit. So make a visit `full` only
for somebody trusted with that.

What a visitor copies, moves, packs or deletes in File Station stops with the
visit. They see their own jobs only.

Nobody is an administrator during a visit, also on an administrator's desktop.
Closed to every visitor: the account's sign-in, users, groups, shares, share
links, settings, security, network, updates, App Center, Docker, backups,
Server folders, tickets for domains, notifications, RAST Remote, RAST Pro and
RAST Deploy. What a visitor sends about a window of a closed app, or one that
shows the server's own files, is left out, and they hear nothing of it: the
account's pages would repeat it with the account's rights. Of events they get
those of the desktop, of files and of open apps (`visit::hears`).
`GET /api/auth/me` has `visit: {name, same}`, and `closed: true` for each closed
app.
Activity Logs name both: `ani (Budi visiting)`.

**The same picture:** a visitor's page lays the desktop out in the size it has on
the account's screen, and shows all of it, smaller or larger, in the middle of
its own (`core/display.ts`, `showStageOf`; a phone keeps its own layout). Each
page says its size and the order of its taskbar on `/api/desktop/live` (`who`:
`size`, `bar`); before that, and while no page of the account is open, the
session's `stage` counts (the size of the account's own desktop: a phone and a
visitor's page leave it out). Places are whole pixels; a window somebody
put partly off the desktop is saved with half a pixel more in `rect.x`, and
stays there on every screen.

A page that takes somebody to a desktop posts the ticket and opens `/`. Two
notes in the tab's `sessionStorage` belong to it, and one in `localStorage`
(`rast.visit.at`, written empty before the ticket is posted: with it, RAST's
page finds the way home however early the visit ends): `rast.visit.back` (written
before: the page under `/guest/` to come back to, instead of `/`) and
`rast.visit.end` (there afterwards: `left` or `ended`).

While `mustChangePassword` is set (administrator reset or temporary password),
every protected endpoint except `/api/auth/me`, `/api/auth/password`,
`/api/auth/logout` and `/api/events` answers `403 password change required
before using RAST`.

## Users (admin)

| Method | Path | Body |
| --- | --- | --- |
| GET | `/api/users?page&perPage&q` | list |
| POST | `/api/users` | `{username, password, role, displayName?, quotaBytes?, active?, mustChangePassword?, groupIds?, folderRules?, appRules?}` (see below) |
| PATCH | `/api/users/{id}` | `{displayName?, role?, active?, quotaBytes?, mustChangePassword?}` |
| DELETE | `/api/users/{id}` | deactivate (data preserved) |
| POST | `/api/users/{id}/password` | `{password, mustChangePassword?}` |
| GET | `/api/users/{id}/sessions` | active sessions |
| DELETE | `/api/users/{id}/sessions` | revoke all |

Rules enforced server-side: cannot demote/deactivate the last active admin,
cannot deactivate yourself.

`POST /api/users` can set up the whole account in one request. `active`
defaults to `true` and `mustChangePassword` to `false`. `groupIds`,
`folderRules` (`[{shareId? | shareName, rule}]`, rule `inherit|none|read|write`)
and `appRules` (`[{appId, rule}]`, rule `inherit|none|allow`) use the same
format as `PUT /api/users/{id}/groups` and `PUT /api/users/{id}/access-rules`.
Everything is validated before anything is written: an unknown group, shared
folder or application, or an invalid rule, answers `400` and creates no
account. The account, its groups and its direct rules are stored in one
transaction; `inherit` rules are not stored. The `user.create` audit entry
lists the groups and rules.

## File Station

Paths are **logical** paths: `/` is the user's home root. Shared folders are
mounted read-only or read-write under `/shared/<name>` (per ACL). Use
`/api/files/roots` to discover them.

| Method | Path | Notes |
| --- | --- | --- |
| GET | `/api/files?path=/&page=1&perPage=100&sort=name&order=asc&q=` | listing: `{path, breadcrumbs:[{name,path}], items:[entry], page, perPage, total, quota:{quotaBytes,usedBytes,freeBytes}}`; folders come first in every order, and names sort with their numbers by value (`file 2` before `file 10`) |
| GET | `/api/files/roots` | `[{name:"Home", path:"/", kind:"home"}, {name:"team", path:"/shared/team", kind:"share", perms:"read|write|admin"}, {name:"Server", path:"/server", kind:"server", perms:"root"}]` (Server: administrators and accounts allowed `server-files`, once the root helper serves files) |
| GET | `/api/files/stat?path=` | single entry |
| POST | `/api/files/mkdir` | `{path}` (parent + name) |
| POST | `/api/files/upload?dir=/&name=file.bin&overwrite=false` | **raw stream** body; `Content-Length` required; returns entry; with `overwrite=true`, `&was=<modifiedAt>` replaces the file only while it is still the one of that time, else 409 `changed` and it stays as it is (one that is gone is written again) |
| POST | `/api/files/upload/init` | chunked upload: `{"dir":"/","name":"file.bin","size":N,"overwrite":false}` → `{uploadId, chunkSize, offset, size, expiresAt}`; quota is reserved at init |
| POST | `/api/files/upload/chunk?uploadId=&offset=` | raw chunk body (max `chunkSize`, normally 64 MiB); offsets must be sequential; returns `{uploadId, received, size, offset}` |
| POST | `/api/files/upload/complete?uploadId=` | finalize chunked upload → file entry |
| DELETE | `/api/files/upload?uploadId=` | cancel chunked upload and release its quota reservation |
| GET | `/api/files/download?path=` | streamed, `Content-Disposition: attachment`, supports `Range`; `X-Rast-Modified` is the `modifiedAt` of the file the bytes are of; with `&drag=<id>` (also for the zip below) the account's pages get `file.dragged` |
| GET/HEAD | `/api/files/archive?path=&path=…` | one zip of up to 100 files and folders, streamed as it is made (`application/zip`, no `Content-Length`); one folder is `<name>.zip`, several items `files.zip`; links, devices and temporary upload files are left out; at most 200,000 entries; Server folders: 400 |
| POST | `/api/files/extract` | `{path}` of a `.zip`, `.tar`, `.tar.gz`/`.tgz` or `.tar.xz`/`.txz` → `{jobId}`; the job unpacks next to the archive (one top-level item keeps its name, otherwise a folder named after the archive; a taken name gets " (2)"), and its result is `{path, files, folders, skipped, bytes}`; links and devices in the archive are skipped, names with `..` or absolute paths fail the job, and quota and a 64 GiB / 200,000-entry cap apply; Server folders: 400 |
| POST | `/api/files/compress` | `{paths:[]}` (up to 500) → `{jobId}`; the job packs them into a new `.zip` in the folder of the first one, which must be writable; it is named after the one item, or after the folder for several, a taken name gets " (2)"; the result is `{path, name, files, bytes}`; links and devices are left out, and an archive that outgrows the free quota is stopped and removed; Server folders: 400 |
| GET | `/api/files/preview?path=` | inline preview for images, PDF, text, video (`mp4`, `m4v`, `webm`, `mov`, `ogv`, `mkv`) and music (`mp3`, `m4a`, `aac`, `ogg`, `oga`, `opus`, `wav`, `flac`); supports `Range`; sandboxed CSP |
| GET | `/api/files/text?path=&maxBytes=262144` | `{content, truncated, encoding}` |
| POST | `/api/files/rename` | `{path, newName}` |
| POST | `/api/files/copy` | `{paths:[], destDir, onConflict?}` → `{jobId}`; up to 500 paths. `onConflict` says what to do about a name that is taken: `fail` (default; 409, also for two items of the same name from different folders), `rename` (the new one becomes `name (2).ext`, also for a copy into its own folder) or `replace` (what is there goes to the recycle bin, and comes back if the copy fails; two folders become one, file by file; a file for a folder, or an item for itself: 409). Server folders take `fail` only. The finished job says what it made: `items` (paths), and `undo`: whether deleting those takes all of it back |
| POST | `/api/files/move` | `{paths:[], destDir, onConflict?}` → `{jobId}`; as for copy; an item inside another one of the list moves with it. The finished job has `items:[{from, to}]` and `undo` (false when folders were joined or files replaced) |
| POST | `/api/files/delete` | `{paths:[]}` → moves to recycle bin, `{jobId}`; up to 500 paths. The finished job has the recycle bin's ids in `trash` |
| GET | `/api/files/search?q=&path=&type=&page=` | recursive search (bounded) |
| GET | `/api/files/usage` | `{quotaBytes, usedBytes, trashBytes, byType:{...}}` |
| GET | `/api/files/tags` | the account's color tags: `{colors, tags:{path:[color]}}` |
| POST | `/api/files/tags` | `{paths, color, on}`: put a color on items or take it off (`on:false` without `color`: all of them); answers as GET. Server folders have no tags (400) |
| GET | `/api/files/tagged?color=&page=&perPage=` | the items with one color, from Home and shared folders |
| GET, POST, DELETE | `/api/files/recents` | the files the account opened last, newest first (`{items:[{…entry, openedAt}]}`) · `{path}`: it opened this file · forget `?path=`, or all |
| GET | `/api/files/trash?page=` | `{items:[{id, originalPath, sizeBytes, kind, deletedAt}], total}` |
| POST | `/api/files/trash/restore` | `{ids:[], onConflict?}`; up to 500; 409, and nothing restored, when two of them are versions of the same path or the path is taken; with `onConflict: "rename"` those are restored beside it as `name (2).ext` |
| POST | `/api/files/trash/delete` | `{ids:[]}` permanent delete (irreversible) |
| DELETE | `/api/files/trash` | empty the bin |

**Server folders.** For an account with `server-files`, paths under `/server`
are the server's own files (`/server/etc/hosts` is `/etc/hosts`), served as
root by the root helper; for everyone else `/server` is an ordinary Home
folder name. The same endpoints work there: listing, stat, mkdir, rename,
upload (raw and chunked; `overwrite` keeps a replaced file's owner and mode),
download/preview (with `Range`), text, copy and move (jobs, also to and from
Home and shared folders) and delete (a job; **for good**, no recycle bin).
Entries carry `server: {owner, group, mode, link?, special?}`. Search answers
400 there (a folder filters by name with `q`). The root folder, top folders,
RAST's own folders and the folders holding them answer 403 to delete, move
and rename; `/proc`, `/sys` and `/dev` answer 403 to every change. When the
root helper is off or older than file support: 503.

Entry object:

```json
{"name":"report.pdf","path":"/docs/report.pdf","kind":"file|dir",
 "size":1234,"modifiedAt":1700000000000,"mime":"application/pdf",
 "readable":true,"writable":true,"trashed":false}
```

Fonts for the apps (every signed-in account; see `src/fonts.rs`): the
fonts in `<data_dir>/fonts`, which web page windows give their app as the
fonts installed on this computer.

| Method | Path | Notes |
| --- | --- | --- |
| GET | `/api/fonts` | `{fonts:[{file, family, style, fullName, postscriptName, size, version}], getting}` (`getting`: RAST fetches fonts of its set now) |
| GET | `/api/fonts/file/{file}?v=<version>` | the font file (`font/ttf`, `font/otf`, `font/collection`, `font/woff`, `font/woff2`); with the listing's `version` the browser keeps it for good; links and other files: 404 |

Share links (accounts that may use File Station; see
`src/storage/links.rs`): anyone with a link reads one file or folder without
signing in, until it expires (1 hour to 90 days) or its owner, or an
administrator, stops it. `/api/links` follows File Station's app policy (403
when it is denied). A link reads as its owner: if the owner is disabled, may
no longer use File Station or share, loses access, or the item is moved,
deleted or replaced by something else, it answers 404. Server folders and the
Home root can't be shared; 500 links per account at most. An administrator's
rules (`/api/links/rules`) say who may share, from where, for how long, and
whether a link needs a password; rules RAST cannot read close every link.

| Method | Path | Notes |
| --- | --- | --- |
| GET | `/api/links` | your links: `{items:[{id, url, path, name, kind, hasPassword, expiresAt, createdAt, downloads, lastUsedAt, ownerId, owner, state?}], total, page, perPage, allowed, passwordRequired, onlyWritable, maxHours}` (the last four: what the rules let you do); `?all=true` (admins) every account's; `?check=true` adds `state`: `ok`, `paused` (its owner may not share it now) or `missing` (the item is gone); `?q=` finds in paths and owners; `?page=&perPage=` (1–200) for one page |
| POST | `/api/links` | `{path, expiresInHours, password?}` → `{link}`; `url` is `/s/<token>`; a password follows the account password rules |
| PATCH | `/api/links/{id}` | `{expiresInHours?, password?}` → `{link}`; its owner only: how long it works from now on, and its password (`""` takes it away). A new password ends what the old one opened |
| DELETE | `/api/links/{id}` | stop a link (its owner or an administrator; anyone else: 404) |
| GET/PUT | `/api/links/rules` | admins: `{who:"everyone"\|"admins"\|"nobody", onlyWritable, passwordRequired, maxHours}` (PUT takes all four); answers `{rules, longestHours}`. `who` and `onlyWritable` (from shared folders, only what one may change) also pause links made before; `passwordRequired` and `maxHours` are for new and changed ones |
| GET | `/api/public/links/{token}?path=&grant=` | public: `{locked:true}` until unlocked; then `{locked:false, name, kind, path, expiresAt, hasPassword}` plus `size, modified` for a file or `entries:[{name, path, kind, size, modified}]` (up to 2,000, folders first) for a folder; `path` is relative to a folder link |
| POST | `/api/public/links/{token}/unlock` | public: `{password}` → `{grant}` (valid one hour); wrong: 403; 10 tries per address and link per 15 minutes |
| GET/HEAD | `/api/public/links/{token}/download?path=&grant=` | public: the file (supports `Range`) or a folder as a zip; counts a download and is audited (`share_link.download`) |

The page `/s/<token>` is the web UI's share page. Audit actions:
`share_link.create`, `share_link.update`, `share_link.delete`,
`share_link.unlock` (wrong password, denied), `share_link.download`;
`settings.update` with object `shareLinks` for the rules; unzipping is
`file.extract` and zipping `file.compress`.

Shared folders (admin CRUD; ACL enforced on every files endpoint):

| Method | Path | Body |
| --- | --- | --- |
| GET | `/api/shares` | `[{id,name,path,description,members:[{userId,username,perms}],groups:[{id,name,rule}],createdAt}]` (`groups`: those with a rule for it, `none`, `read` or `write`) |
| POST | `/api/shares` | `{name, description?, members:[{userId, perms:"read|write|admin"}]}` |
| PATCH | `/api/shares/{id}` | `{name?, description?, members?}` |
| DELETE | `/api/shares/{id}` | removes the share definition, keeps data |

## Docker (admin; app id `applications`)

Requires `RAST_DOCKER_ENABLED=true` and a running `rast-worker.service`.
When unavailable: `503` with `{"error":{"code":"unavailable","message":"docker worker unavailable"}}`
and `/api/docker/status` reports why.

| Method | Path | Notes |
| --- | --- | --- |
| GET | `/api/docker/status` | `{enabled, available, version, reason, workerVersion, workerOutdated}`; `workerOutdated` is true when the Docker helper runs another RAST version (it needs `systemctl restart rast-worker.service`; helpers before 0.9.1 report no version) |
| GET | `/api/apps` | managed apps with status (read-only grant: no `env`/`compose`; `envCount`, `secretCount`, first line of `lastError`) |
| POST | `/api/apps` | `{name, compose, env:[{key,value,secret}]}` → validates compose then `{app, jobId}` |
| GET | `/api/apps/catalog` | one-click app catalog: `{items:[{id, name, category, summary, description, website, color, monogram, images, notes, open:{port, path}, fields:[{key, label, kind, default, help, prefill}], compose}]}`. `kind` is `port`, `text`, `username`, `password`, `secret`, `hosts` or `timezone`; `prefill` is `hostname` or `timezone` (a hint for the form) |
| POST | `/api/apps/catalog/{id}/install` | `{name?, values:{KEY: value}}` → `{app, jobId}` like `POST /api/apps`. Values are checked against the template (`400` with the reason); `secret` fields are generated here and any value sent for them is ignored; `password` and `secret` values are stored as secret env. The job (kind `app.deploy`) downloads every image first, then deploys. Unknown id → `404` |
| GET | `/api/apps/{id}` | detail: status, containers, ports, volumes, resources, lastError |
| POST | `/api/apps/{id}/start` | |
| POST | `/api/apps/{id}/stop` | |
| POST | `/api/apps/{id}/restart` | |
| POST | `/api/apps/{id}/redeploy` | `{compose?, env?}` |
| GET | `/api/apps/{id}/logs?tail=200` | `{lines:[{ts,stream,message}]}` (admin only) |
| GET | `/api/apps/{id}/history` | deployment history (read-only grant: no `detail`) |
| DELETE | `/api/apps/{id}?removeVolumes=false` | confirmation required; volumes kept by default |
| GET | `/api/docker/containers` | every container on the host (`docker ps -a`), flagged `managed:true|false` with the app `slug` |
| POST | `/api/docker/import` | `{containerIds:[]}` explicit import |

Env values marked `secret:true` are encrypted at rest and returned masked
(`"••••"`); submit a new value to change them.

Catalog templates are compiled into the binary from
`src/docker/catalog/templates/*.toml`. An installed catalog app is an ordinary
managed app: its Compose file reads the form values as `${KEY}` from the app's
`.env`, and the worker validates it with the same sandbox policy as any other
app. Templates use named volumes and published ports only.

### Docker engine (admin only)

Raw containers, images and volumes, as in Docker Desktop. Container ids are the
full id or a unique prefix of at least 12 hex characters. Changes are audited
(`docker.container.*`, `docker.image.*`, `docker.volume.remove`) and announced
with the admin event `docker.inventory`. A refusal by Docker (image in use,
container gone…) is `409 conflict` with Docker's message.

| Method | Path | Notes |
| --- | --- | --- |
| GET | `/api/docker/containers/{id}` | `{container, inspect, managed, slug, appId, terminal:{allowed, reason}}`; `inspect` has image, command, ports, mounts, env, labels, restart policy, privileged, networks, times, exit code, health |
| POST | `/api/docker/containers/{id}/start` | `docker start` |
| POST | `/api/docker/containers/{id}/stop` | `docker stop` |
| POST | `/api/docker/containers/{id}/restart` | `docker restart` |
| DELETE | `/api/docker/containers/{id}?confirm=<name>` | `docker rm --force`, never `-v`: volumes stay. `confirm` must equal the container name. Containers of a managed app → `409` (delete the app) |
| GET (WebSocket) | `/api/docker/containers/{id}/terminal` | Interactive shell in a running container; see below |
| GET | `/api/docker/containers/{id}/logs?tail=300&since=<unix secs>` | `{lines:[{ts, stream:"stdout"|"stderr", message}], tail}`, both streams merged by time; `tail` ≤ 2000 |
| GET | `/api/docker/stats` | `{items:[{id, name, cpuPercent, memoryBytes, memoryLimitBytes, memoryPercent, netRxBytes, netTxBytes, blockReadBytes, blockWriteBytes, pids}], sampledAt}` |
| GET | `/api/docker/images` | `{items:[{id, repository, tag, reference, digest, sizeBytes, size, createdAt, createdSince, containers, usedBy:[names], inUse}], totalBytes}`; untagged images have an empty `reference` |
| GET | `/api/docker/images/inspect?image=<ref>` | `{id, tags, exposedPorts:[{port, protocol}], volumes:[paths], env:[{key, value}], cmd, entrypoint, workingDir, user, os, architecture, sizeBytes, created}`; `404` when the image is not on the server. Used to prefill "Run image", which creates a normal app through `POST /api/apps` |
| POST | `/api/docker/images/pull` | `{image}` → `{jobId, image}`; job kind `docker.pull`, audited when it ends |
| POST | `/api/docker/images/remove` | `{image}` (reference or id); never forced, so images in use stay |
| POST | `/api/docker/images/prune` | removes untagged images no container uses → `{deleted, reclaimed}` |
| GET | `/api/docker/volumes` | `{items:[{name, driver, scope, mountpoint, labels, project, anonymous, inUse, usedBy:[names], app}]}`; `app` is the managed app slug that owns it |
| POST | `/api/docker/volumes/remove` | `{name, confirm}`; `confirm` must equal `name`. Volumes in use or owned by a managed app → `409` |

Image references accept letters, digits and `. _ - / : @`, must start with a
letter or digit and have no empty path segment. Volume names follow Docker's
`[A-Za-z0-9][A-Za-z0-9_.-]*`.

`terminal.allowed` is false for privileged containers, containers sharing the
host's processes, memory (IPC) or network, with devices or extra capabilities
such as `SYS_ADMIN`, and containers that bind-mount `/`, a system folder
(`/etc`, `/root`, `/home`, `/usr`, `/var/lib`, `/proc`, …), a parent of one
(such as `/var`) or the Docker socket.

#### Container terminal

`GET /api/docker/containers/{id}/terminal` upgrades to a WebSocket. The
request must come from the RAST page: its `Origin` must match the host it was
sent to or `public_url` (otherwise `403` before the upgrade). Then:

1. Within 10 seconds the browser sends a text message
   `{"type":"start","csrf":"<csrfToken from /api/auth/me>","cols":N,"rows":N}`.
2. The server answers `{"type":"ready","container":"<name>"}` once the shell
   runs, or `{"type":"error","message":"…"}` and closes (bad token, container
   stopped or refused by the terminal policy, 4 terminals already open, …).
3. Keyboard input goes as binary messages, terminal output comes back as
   binary messages; `{"type":"resize","cols":N,"rows":N}` changes the size
   (cols 10–500, rows 2–200).
4. When the shell ends the server sends `{"type":"exit","code":N}` (`null`
   when unknown) and closes. Closing the WebSocket hangs up the shell.

The session is re-checked every minute; signing out, a revoked session or a
lost admin role sends an `error` message and closes the terminal. A terminal
without keyboard input for 60 minutes is closed. Every opening is audited as
`docker.container.exec` (success or failure, never the typed commands).

`GET /api/studio/projects/{id}/terminal` speaks the same, for a web app: a
shell in its live deployment, as the app runs there (its user, `/app`, its
variables and database). It is refused with an `error` message when the app
is not deployed, is stopped, serves pages, or when its container is not the
one RAST made for it; `ready` names the deployment (`"deployment #3"`).
`?service=<name>` opens the shell in what runs beside the app under that name,
such as its database, with the variables it was made with. Openings are
audited as `webapp.terminal`.

## Terminal

Root shells on the server for administrators; shells in their own sandbox
container for accounts granted the `terminal` app ([TERMINAL.md](TERMINAL.md)).
The app policy refuses everyone else (`403`).

| Method | Path | Notes |
| --- | --- | --- |
| GET | `/api/terminal` | administrators: `{available:true, mode:"root", shellUser, open, max, sessions:[{id, number, createdAt, attached, program}]}` or `{available:false, reason:"off"\|"error", message?, enableCommand}`; others: `{available:true, mode:"sandbox", shellUser, image:"ready"\|"building"\|"missing"\|"failed", imageError, limits:{memoryMb, cpus, network}` (`null`: no limit, see App resources), max, sessions}` or `{available:false, mode:"sandbox", reason:"docker"\|"error", message}` |
| POST | `/api/terminal/setup` | sandboxes: start building the image if it is missing (returns at once: `{image, imageError}`; poll `GET /api/terminal`) |
| DELETE | `/api/terminal/sessions/{id}` | end one of the caller's shells (audited `terminal.close`) |
| GET (WebSocket) | `/api/terminal/ws` | open a shell or show an open one again; see below |

The WebSocket follows the container terminal's rules (same origin, CSRF token
in the first message, session re-checked every minute) with these
differences: the start message may carry `"session":"<id>"` to reattach to an
open shell (its recent output is sent first); `ready` is
`{"type":"ready","session":{…},"created":bool}`; several WebSockets may show
one shell, and all may type in it. It has the size of the one that typed last:
`{"type":"size","cols":N,"rows":N,"mine":bool}` says which size and whether it
is this one's (`"visible":false` in the start message leaves the size to the
others). `{"type":"detached"}` says that another server took the shell over.
Closing the WebSocket only detaches — the shell keeps running. A new shell is audited as `terminal.open`
(detail `root` or `sandbox`). A new sandbox shell is refused while the image
is not built yet or the home folder is over its quota.

## VS Code (app id `vscode`)

The App Center package `code-server` ([VSCODE.md](VSCODE.md)). Administrators
once it is installed; others only when granted the `vscode` app (`403`
otherwise).

| Method | Path | Notes |
| --- | --- | --- |
| GET | `/api/code/status` | `{installed, version, network, canKeepRunning, keepRunning}` (`network`: whether the caller's code-server reaches the network: administrators; `keepRunning`: it goes on without an open window) |
| POST | `/api/code/start` | start the caller's code-server, or find it running → `{state:"running", version, url, home:"/home/<name>", shares:[{name, path:"/shared/<name>", write}], workspace, restartForShares}` (`url` is `/code/?workspace=/rast/RAST.code-workspace` when shared folders are mounted, else `/code/?folder=/home/<name>`; `shares` are the shared folders mounted with the caller's access, writable only with write access; `restartForShares`: it was given shared folders that show once it starts again), or `{state:"preparing", message}` while the sandbox image is being built (try again). 409 when the package is not installed, the account name cannot be used, the home folder is over its quota or too many run on the server; 503 without Docker. A new one is audited as `code.start` |
| POST | `/api/code/stop` | stop the caller's code-server → `{}` |
| POST | `/api/code/keep` | `{on}` → `{keepRunning}`: keep the caller's code-server running without an open window, or stop it again once its window is closed (administrators). Audited as `code.keep`; publishes `code.changed` to the caller |
| GET | `/api/code/browser-state` | `{account, state, updatedAt}`: what the caller's VS Code keeps in the browser (layout, trusted folders, disabled extensions, profiles, recent folders, terminal history), as its window last saved it; `state` and `updatedAt` are null before the first save |
| PUT | `/api/code/browser-state` | `{state:{version:1, databases:{"vscode-web-state-db…": {key: value}}, local:{userDataProfiles?, profileAssociations?}}}` → `{updatedAt}` (grows with every save). Only VS Code's own databases and keys; 400 otherwise or over 4 MB |
| GET | `/api/settings/app-resources` | administrators: `{admin:{memoryMb, cpus}, user:{memoryMb, cpus}, defaults:{admin, user}, minMemoryMb, host:{memoryMb, cpus}}`: the most each of one person's apps may use (VS Code, the Android phone, Terminal sandboxes, App Center apps' browser sessions), for administrators and for other users; an App Center app's own server gets the larger of the two. `null` is no limit (the default). `/api/settings/vscode` is the same, its earlier name |
| PUT | `/api/settings/app-resources` | administrators: `{admin:{memoryMb, cpus}, user:{memoryMb, cpus}}` (`null`: no limit) → the same plus `applied:{now, later, failed}`: the running VS Codes and Android phones that use them now, that keep their memory until they start again (it got less), and that could not be changed; Terminal gets them with its next window, other apps when they start again. 400 for more than the server has. Audited as `settings.update`; publishes `settings.changed` (`appResources`) to administrators |
| any | `/code/…` | the caller's own code-server (`/code` redirects to `/code/`). 404 page when the package is not installed, 503 when the caller's code-server is not running. Requests other than GET/HEAD/OPTIONS, and WebSockets, must come from RAST's own origin (403). `rast_*` cookies, `Authorization`, `Forwarded`, `X-Forwarded-*` and `X-RAST-*` are not passed on; `rast_*` `Set-Cookie`, `Clear-Site-Data` and `Service-Worker-Allowed` are not passed back; answers carry `X-Frame-Options: SAMEORIGIN`. WebSockets are checked every minute (session, account, role, grant) |

## RAST Code (app id `rast-code`)

The server side of the App Center package `rast-code`
([RAST-CODE.md](RAST-CODE.md)), an app of RAST Pro. Administrators once it is
installed; others only when granted the `rast-code` app (`403` otherwise).
Both need a RAST Pro license that opens it on this server. Its files go
through [File Station's API](#file-station).

| Method | Path | Notes |
| --- | --- | --- |
| GET | `/api/rast-code/access` | whether the caller may open it now → `{}`. 403 without a license (`RAST Code requires an active RAST Pro license.`) or a grant, 503 while RAST Pro cannot tell, 409 when the package is not installed |
| POST | `/api/rast-code/start` | start the caller's server program, or find it running → `{state:"running", version, url, pages}` (`pages`: where the pages of extensions are, below), or `{state:"preparing", message}` while the sandbox image is being built (try again). 409 when the package is not installed, the account name cannot be used, the home folder is over its quota or too many run on the server; 403 and 503 also as for `access`; 503 without Docker. A new one is audited as `editor.start` |
| POST | `/api/rast-code/stop` | stop it, its terminals too → `{}` |
| GET (WebSocket) | `/api/rast-code/server/ws` | the caller's own program: terminals, searches, Git, language servers. Its page must come from RAST's own origin (403); checked every minute (session, account, role, grant). `503` when it is not running |
| any | `/api/rast-code/server/{path}` | the rest of the program, as data for the window: only `Content-Type`, `Content-Encoding`, `ETag`, `Last-Modified`, `Cache-Control` and `Vary` of an answer are passed on, scripts and style sheets as `text/plain`, all under a policy that runs nothing. A redirect is a `502` |
| GET | `/api/rast-code/webview/{key}/{path}` | pages that extensions show, and their files, for frames in the window. No session: the key comes with `start`, belongs to one session of the account and ends with it (404). Each answer gets RAST's own policy: an opaque origin (`sandbox` without `allow-same-origin`) that runs its scripts and may use the web over HTTPS |

## Hardware (admin)

The server's CPU, memory, GPUs, accelerators, V4L2 devices and disks, and the
video codecs that test encodes confirmed ([TERMINAL.md](TERMINAL.md#hardware-probe)).
Administrators only: without a session these routes answer 401, and other
accounts get 403. Serial numbers and GPU UUIDs are never read.

| Method | Path | Notes |
| --- | --- | --- |
| GET | `/api/hardware` | the report below; answers at once, also while a scan runs (`scanning: true`) |
| POST | `/api/hardware/rescan` | CSRF token required; starts a scan that ignores the stored probe and answers the report right away with `scanning: true`; a scan that already runs is joined, and during an install the install's own scan follows when it ends (audited `hardware.rescan`). Devices that have leases are skipped and keep their earlier results; with a helper older than `hardware` 3 and leases present the answer is 409 `in_use` |
| POST | `/api/hardware/install` | CSRF token required; `{package}`; installs a package of the report's `install[]` as a job and answers `{jobId}` (answers below); when the job succeeds a Rescan starts (devices in use are left out as for Rescan); audited `hardware.install` |
| GET | `/api/hardware/leases` | the encoders' devices with their slots and use, and every lease (below) |
| DELETE | `/api/hardware/leases/{leaseId}` | CSRF token required; ends a lease: `{ended: true}`, or 404 `unknown_lease`. The app reads the reason `ended-by-admin` |
| PUT | `/api/hardware/devices/{key}/slots` | CSRF token required; `{slots: 0-32}` or `{slots: null}` (the default); answers the device as `GET /api/hardware/leases` shows it. Running leases stay; new ones wait for room. 400 `bad_request`, 404 `unknown_device` (audited `hardware.slots`) |
| GET | `/api/hardware/grants` | the devices and the app packages with a server program, and which device each app may use (below) |
| PUT | `/api/hardware/grants/{appId}/{key}` | CSRF token required; `{allowed: true\|false}`; answers `{appId, key, allowed, endedLeases}`. Taking a grant back ends the app's leases on that device in the same request. 400 `bad_request`, 404 `unknown_app`, 404 `unknown_device` (only with `allowed: true`); audited `hardware.grant` and `hardware.revoke` |
| GET | `/api/hardware/sessions` | the running browser sessions, the limits and what a start still needs (below) |
| DELETE | `/api/hardware/sessions/{sessionId}` | CSRF token required; ends a session and its lease: `{ended: true}`, or 404 `unknown_session`. The app reads the reason `ended-by-admin`; audited `hardware.session.end` under the administrator's name |
| PUT | `/api/hardware/grants/{appId}/sessions` | CSRF token required; `{allowed: true\|false}`; the Browser sessions switch. Answers `{appId, key: "sessions", allowed, endedSessions}`. Taking it back ends the app's sessions in the same request. 400 `bad_request`, 404 `unknown_app`, 409 `not_declared` (only with `allowed: true`: the app's manifest has no `app.server.sessions`); audited `hardware.grant` and `hardware.revoke` |
| PUT | `/api/hardware/grants/{appId}/webapps` | CSRF token required; `{allowed: true\|false}`; the Web apps switch: the app may see and deploy the server's web apps through host API 14, and from host API 15 hand over their files and make previews. Answers `{appId, key: "webapps", allowed}`. 400 `bad_request`, 404 `unknown_app`, 409 `not_declared` (only with `allowed: true`: the app's manifest has no `app.server.webApps`); audited `hardware.grant` and `hardware.revoke` with the detail `Web apps` |
| PUT | `/api/hardware/grants/{appId}/engine` | CSRF token required; `{allowed: true\|false}`; the Run web apps switch: the app may make and run web apps through the app engine (host API 16) and take over those Web Apps runs. Answers `{appId, key: "engine", allowed}`. Taking it back leaves its web apps running. 400 `bad_request`, 404 `unknown_app`, 409 `not_declared` (only with `allowed: true`: the app's manifest has no `app.server.engine`); audited `hardware.grant` and `hardware.revoke` with the detail `Run web apps` |

Response (camelCase; trimmed):

```json
{
  "scannedAt": 1796471980000,
  "scanning": false,
  "cpu": {"model": "…", "vendor": "…", "architecture": "x86_64", "sockets": 1,
          "cores": 8, "threads": 16, "flags": {"avx2": true, "avx512": false, "aes": true}},
  "memory": {"totalBytes": 33500000000, "swapTotalBytes": 0},
  "gpus": [{"pciAddress": "0000:00:02.0", "vendor": "…", "name": "…", "driver": "i915",
            "bootVga": true, "card": "card1", "renderNode": "renderD128",
            "available": true, "problem": null, "nvidia": null}],
  "accelerators": [{"node": "accel0", "pciAddress": "…", "driver": "…"}],
  "v4l2": [{"node": "video0", "name": "…", "driver": "uvcvideo", "camera": true,
            "m2m": null, "encodes": null, "decodes": null}],
  "disks": [{"name": "nvme0n1", "kind": "nvme", "transport": "nvme",
             "model": "…", "sizeBytes": 1000204886016, "removable": false}],
  "video": [{"device": "cpu", "pciAddress": null, "api": "software", "codec": "h264",
             "direction": "encode", "element": "x264enc", "confirmed": true,
             "failure": null, "error": null, "hint": null, "ms": 600, "bytes": 321561}],
  "summary": {"h264Encoders": [{"api": "software", "device": "cpu", "element": "x264enc"}]},
  "probe": {"state": "done", "message": null, "fromCache": false,
            "tools": {"gstreamer": "1.28.2"}, "tests": 1, "confirmed": 1,
            "units": 3, "skipped": 0, "startedAt": 1796471900000, "finishedAt": 1796471980000}
}
```

- `scannedAt` is empty (`null`) until the first scan ends.
- The inventory (`cpu`, `memory`, `gpus`, `accelerators`, `v4l2`, `disks`) is
  read from `/sys` and `/proc` and is present in every state. `disks[].kind`
  is `nvme`, `ssd` or `hdd`; `transport` is `usb`, `sata`, `nvme`, `mmc`,
  `virtio` or `other`.
- A GPU with the NVIDIA driver carries `nvidia`: the kernel module and
  library versions, `mismatch` (the loaded module and a library differ),
  `deviceMinor` and `nvml` (from the probe: name, driver and CUDA versions,
  memory, encoder sessions and capacity, or an `error`).
- V4L2 nodes driven by `uvcvideo` are cameras: listed, never opened. For
  the others `m2m`, `encodes` and `decodes` fill in once the probe has looked.
- `video[]` has one entry per test. `api` is `nvenc`, `vaapi`, `v4l2` or
  `software`; `codec` is `h264`, `hevc` or `av1`; `direction` is `encode` or
  `decode`. A test that did not confirm names its `failure`
  (`missing-element`, `failed`, `no-output`, `timeout`, `no-device`,
  `driver-mismatch`, `skipped`) with an `error` and, when RAST knows which
  userspace is missing, a `hint`.
- `system` describes the server's distribution, read from `/etc/os-release`
  and the package manager's own files: `{"name": "Fedora Linux 44",
  "id": "fedora", "versionId": "44", "family": "dnf", "flavor": "fedora",
  "manager": "dnf", "immutable": false, "nvidiaDownload": true}`. `family` is
  the package manager of the distribution's family (`apt`, `dnf`, `zypper` or
  `pacman`; `null` when RAST has no table for the system) and `flavor` the
  naming of its packages (`debian`, `ubuntu`, `fedora`, `el`, `opensuse` or
  `arch`). `manager` is the tool the Install button runs: the family's, when
  it is present and the system is not image-based, else `null`. `immutable`
  marks an image-based system, which gets the needs and NVIDIA's download but
  no package manager install. `nvidiaDownload` is true when the NVIDIA module
  is loaded on x86_64 or aarch64.
- A row that is missing something RAST can name carries `need`, the answer to
  "what does this encoder need": `{"need": "intel-va-driver", "label": "Intel
  VA-API driver", "upstream": "Intel media-driver", "package":
  "intel-media-driver", "manager": "dnf", "version": null, "source":
  "distro", "fallback": null, "repository": {"id": "rpmfusion-nonfree",
  "name": "RPM Fusion nonfree", "enabled": false, "url":
  "https://rpmfusion.org/Configuration"}}`. The needs are neutral (the
  encoder's own words); RAST computes the package from the server's
  distribution. A need without a package for this distribution has `package`,
  `manager` and `source` set to `null` and only `label` and `upstream` to
  show. The row's `install` field in `video[]` is that same object (`null`
  when nothing is missing). A page loaded from before this field still reads
  `package` and `version`.
- The top-level `install` array has one entry per distinct package that has an
  Install or a repository line. Each entry has:

| Field | Meaning |
| --- | --- |
| `need` | the first need the entry covers (`needs` holds all) |
| `label` | that need's plain name |
| `upstream` | the project behind it (for a need with no package) |
| `package` | the package the manager installs, or `NVIDIA-Linux-<arch>-<version>` for NVIDIA's download; the name `POST /api/hardware/install` takes |
| `manager` | `apt`, `dnf`, `zypper` or `pacman`; `null` for NVIDIA's download |
| `version` | the loaded NVIDIA module's version for NVIDIA libraries, else `null` |
| `source` | `distro` (the manager's repositories) or `nvidia` (NVIDIA's download) |
| `fallback` | `nvidia` when the distribution has no package at the loaded driver's version and the install goes on with NVIDIA's download inside the same job; else `null` |
| `repository` | `{id, name, enabled, url}` of the third-party repository the package comes from (RPM Fusion, EPEL, Debian non-free, Ubuntu multiverse, openSUSE's OpenH264 repository), else `null`. `url` is the repository's how-to page over `https`. RAST reads these repositories and never turns one on |
| `licenseUrl` | NVIDIA's license page for the driver version (`https://download.nvidia.com/...`) when the entry can use NVIDIA's download, else `null`; the page shows it before Install |
| `needs`, `labels` | the ids and plain names of every need the package covers |
| `fixes` | the `video[]` rows the package fixes: `[{"device", "pciAddress", "api", "codec", "direction"}]` |
| `installing`, `jobId` | follow a running install (the page reads `hardware.changed` and the job) |
| `for` | `video` for an entry some video row or the GStreamer tools name; `sessions` for an entry only Browser sessions need (shown under that part of the page) |
| `manual` | `{name, url}`, only on an entry whose need has a project page: Ubuntu's Chromium is a snap, so its entry has `package`, `manager` and `source` set to `null` and links Google Chrome |

  While an installed app declares `app.server.sessions`, `install[]` also lists
  the Browser session needs that the session requirements (`GET /api/hardware/sessions`
  `requirements`) call missing: `pasta`, `nftables`, `xvfb`, `pulseaudio`,
  `chromium` and `gst-base`. They resolve through the same per-distribution
  tables and repository checks as the video needs (a repository that is off
  shows its `repository` line and answers `repository_off`), and a package a
  video row already names stays one entry with every need in `needs`. Without
  such an app none of them show. `POST /api/hardware/install` takes a session
  package only while it is in the current `install[]` (an entry with a `manual`
  page and no package answers `not_suggested`); when the job succeeds the
  session requirements are read again, so the row leaves with the Rescan.

  The install runs the manager in its own unit `rast-component-hw-<package>`
  (the root helper, as for server components). It simulates first and refuses
  a plan that would remove, upgrade or downgrade an installed package, so
  nothing installed changes; NVIDIA libraries install at exactly the loaded
  module's version. When the plan would change other packages or the
  distribution has no package at that version, the install goes on with
  NVIDIA's download if the entry has `fallback: "nvidia"`. NVIDIA's download
  runs in the job: RAST downloads the installer over HTTPS from
  `download.nvidia.com`, checks it against NVIDIA's checksum, and the root
  helper keeps the video libraries only
  ([TERMINAL.md](TERMINAL.md#nvidia-libraries)).

  `POST /api/hardware/install {package}` answers:

| Status | Code | When |
| --- | --- | --- |
| 200 | none: `{jobId}` | the job started |
| 400 | `bad_request` | a body that is not `{package}` |
| 404 | `not_suggested` | the name is not the `package` of a current `install[]` entry, or an NVIDIA entry no longer matches the loaded module |
| 409 | `in_progress` | an install or a scan runs |
| 409 | `repository_off` | the entry's repository is off; the answer also carries `repository` (`{id, name, enabled, url}`). Turn it on, then Rescan |
| 409 | `helper_restart` | NVIDIA's download needs the root helper at `hardware` 4 and the running helper is older: `sudo systemctl restart rast-terminal.service`, then Install again |

  Audit action `hardware.install` has one line of detail, without addresses:
  `Intel VA-API driver: intel-media-driver with dnf: installed`, `NVIDIA video
  encoding library: NVIDIA-Linux-x86_64-595.112.07 from NVIDIA (sha256
  8a0aa63b…): kept libnvidia-encode.so.595.112.07, libnvcuvid.so.595.112.07`
  (a fallback starts with the distribution's reason), or `… failed (<the
  package manager's last error line>)` with any `user:password@` removed from
  the address in it.
- `summary.h264Encoders` lists the confirmed H.264 encoders in this order:
  NVENC, VA-API, V4L2 M2M, software.
- `probe.state` is one of:

| State | Meaning |
| --- | --- |
| `waiting` | no scan has finished yet (RAST starts the first one 20 seconds after it starts) |
| `done` | the root helper ran the test encodes (`probe.fromCache` is true when the stored probe of the same hardware and drivers was reused) |
| `no-tool` | the helper answered, but no encoder tool is installed (`gstreamer1.0-tools`); nothing is confirmed |
| `helper-off` | the root helper is off; `probe.message` names `sudo rast terminal enable` |
| `helper-old` | the helper runs from before this API; `probe.message` asks for a restart of `rast-terminal.service` (open root shells end) |
| `failed` | the helper did not answer, refused, or its probe did not finish; `probe.message` says why |

Only `done` and `no-tool` probes are stored (in settings, with a fingerprint of
the hardware, drivers and codec libraries). A `failed` probe is tried again by
the next scan. Rescan always asks the helper again.

A device is known by its `key`: the PCI address of a GPU
(`0000:01:00.0`), the node name of a V4L2 encoder (`video11`) or `cpu`. After a
Rescan that skipped leased devices, their `video[]` rows carry `"kept": true`
and `probe.kept` counts them; `probe.skipping` lists their keys while the scan
runs.

`GET /api/hardware/leases` (camelCase; trimmed):

```json
{
  "revision": 41,
  "devices": [{"key": "0000:00:02.0", "id": "gpu0", "kind": "gpu", "vendor": "intel",
               "label": "UHD Graphics 630", "apis": ["vaapi"], "codecs": ["h264", "hevc"],
               "available": true, "message": null, "state": "awake", "encoderPercent": 6.0,
               "slots": 4, "slotsDefault": 4, "used": 1, "apps": 1}],
  "leases": [{"leaseId": "hl_q8KX2m4TfJ1vZ7bNc0rW5a",
              "app": {"id": "browser", "name": "RAST Browser"},
              "user": {"id": 7, "username": "maya", "displayName": "Maya"},
              "kind": "video-encode", "codec": "h264", "width": 1920, "height": 1080, "fps": 60,
              "api": "vaapi", "element": "vah264enc", "device": "0000:00:02.0", "slots": 1,
              "startedAt": 1796529600000}]
}
```

- `codecs` are the codecs the device confirmed for encoding; `message` says why
  it encodes nothing. `apps` counts the apps that may use it. `slots` is the
  number in force and `slotsDefault` the default (NVENC 4, VA-API 4, V4L2 1,
  CPU max(1, ⌊cores ÷ 4⌋)); a lease costs ⌈width × height × fps ÷ (1920 ×
  1080 × 60)⌉ slots, at least 1, and `used` counts them. A lease's `device`
  is the device's `key`.
- Leases live in memory. They end when the app ends them, an administrator
  ends them or takes the grant back, the app's server stops or restarts, the
  account loses the app or is deactivated or deleted, the device leaves or
  becomes unavailable, or RAST stops.
- Apps reach the same encoders through host API 12
  ([APP-PACKAGES.md](APP-PACKAGES.md)); package routes are not part of this
  API.

`GET /api/hardware/grants` (trimmed):

```json
{
  "devices": [{"key": "0000:00:02.0", "id": "gpu0", "kind": "gpu",
               "label": "UHD Graphics 630", "present": true},
              {"key": "cpu", "id": "cpu", "kind": "cpu", "label": "CPU · 6 cores", "present": true}],
  "apps": [{"appId": "browser", "packageId": "rast-browser", "name": "RAST Browser",
            "running": true, "devices": ["0000:00:02.0", "cpu"], "leases": 1,
            "sessions": false, "webApps": null, "engine": null}]
}
```

Grants are per app package and device, none by default (the CPU needs one
too). They are removed with the package: when it is uninstalled, or when its
last version is removed. A grant for a device that left stays listed with
`present: false`. `sessions` is the Browser sessions switch: `null` when the
app's manifest declares no `app.server.sessions`, otherwise `false` (the
default) or `true`. `PUT /api/hardware/grants/{appId}/sessions` sets it; it
goes with the package like the device grants. `webApps` is the Web apps
switch, the same way: `null` when the manifest has no `app.server.webApps`,
otherwise whether it is on (`PUT /api/hardware/grants/{appId}/webapps`).
`engine` is the Run web apps switch, for `app.server.engine` and
`PUT /api/hardware/grants/{appId}/engine`.

`GET /api/hardware/sessions` (camelCase; trimmed):

```json
{
  "revision": 12,
  "limits": {"perServer": 4, "running": 1},
  "requirements": {"ready": true, "helper": "ok",
                   "browser": {"state": "ok", "name": "Google Chrome", "version": "158.0.8127.36"},
                   "network": {"state": "ok"}, "display": {"state": "ok"},
                   "media": {"state": "ok"}, "audio": {"state": "ok"}},
  "sessions": [{"sessionId": "s3f9a0c41d2b7e655",
                "app": {"id": "browser", "name": "RAST Browser"},
                "user": {"id": 7, "username": "maya", "displayName": "Maya"},
                "kind": "browser", "browser": "Google Chrome 158",
                "encoder": "NVIDIA GPU (nvenc)", "width": 1920, "height": 1080,
                "audio": true, "startedAt": 1796529600000}]
}
```

- A session is a browser that RAST runs for one account of one app package
  that an administrator allowed (`sessions` above). Sessions live in memory;
  a RAST restart ends them with the apps' servers. The list holds no URL, page
  title or address.
- `requirements` is what a start needs: `helper` is `ok`, `old` or `off`;
  `browser`, `network`, `display`, `media` and `audio` are `{state: "ok"}` or
  `{state: "missing", need?, message}`. `ready` is true when everything but
  `audio` is `ok`; without PulseAudio sessions start without sound. The
  missing parts also appear as Install rows (`for: sessions`) in `install[]` of
  `GET /api/hardware` while an installed app declares sessions.
- `limits.perServer` is 4 (a constant); one account has one session per app.
- A session ends with reason `exited` and a detail: `sandbox`, `uplink`,
  `display`, `crashed`, `profile-changed` (the mounted profile was not the
  folder the helper checked), `addresses` (the rules for the server's
  addresses were not applied), `disk` (downloads over 4 GiB, the profile over
  8 GiB, or the data disk nearly full) or `helper` (the root helper did not
  answer three status calls in a row, so its checks could not run).
- `requirements.users` is `{state: "missing", message}` while fewer than 100
  system user ids are free for a new browser user (a start then refuses with
  `no_system_uids`); it is not part of `ready`.

Activity log actions: `hardware.rescan` (with the devices skipped),
`hardware.grant` and `hardware.revoke` (the app; a revoke also records
the leases it ended, and an uninstall records it too), `hardware.slots` (the
device key, "UHD Graphics 630: 4 → 1"), `hardware.lease.start` and
`hardware.lease.end` (filed under the account the work is for; a refusal is
`hardware.lease.start` with result `failure` and its code, at most once per
app, account and code per minute; an end records its reason, and `rast-stopped`
for leases open when RAST stops), `hardware.session.start` and
`hardware.session.end` (filed under the account the session is for; start
reads "Google Chrome 158 · 1920×1080 · NVIDIA GPU (nvenc) · sound on", end
reads "stopped after 42 min", "exited (sandbox)" or the like; an administrator
who ends a session, or takes the grant back, is the actor of the end; a refused
start is `hardware.session.start` with result `failure` and its code, at most
once per app, account and code per minute). The grant of `sessions` is
`hardware.grant` with the detail "Browser sessions", and its revoke
`hardware.revoke` with "Browser sessions" and, when it ended sessions, "; 1
session ended". Entries carry no URL, message or page title.

Live updates: the `hardware.changed` event (administrators only) with
`{scanning}` fires when a scan starts and when it ends. Read
`GET /api/hardware` again when it arrives. `hardware.leases` (`{revision,
used}`, at most one per second) fires when a lease starts or ends or slots
change; `hardware.grants` (`{appId}`) when a grant changes or a package with
grants is removed. Read `GET /api/hardware/leases` or `/grants` again.
`hardware.sessions` (`{revision, running}`, administrators only, at most one
per second) fires when a browser session starts or ends; read `GET
/api/hardware/sessions` again. A `sessions` grant change fires
`hardware.grants`.

## RAST AI (app id `agent`)

RAST AI is an App Center app package; its source, API reference and
releases live in the package repository:
<https://github.com/Enricko/rast-packages/tree/main/apps/ai-agent>. RAST
hands `/api/ai/*` to the package's server while it runs.

## Mail (app id `mail`)

Every account gets `username@<domain>` once an administrator sets the mail
domain; shared addresses go to accounts and groups. Setup:
[MAIL.md](MAIL.md).

| Method | Path | Notes |
| --- | --- | --- |
| GET | `/api/mail` | `{domain, addresses:[{id, address, kind, name, counts:{inbox?, spam?, drafts?}}], sending, receiving, maxMessage}` (makes the account's own address when missing) |
| GET | `/api/mail/threads?box=all\|<addressId>&folder=inbox\|starred\|sent\|drafts\|all\|spam\|trash&q=&page=` | 50 conversations a page: `{threads:[{threadId, addressId, latestId, subject, snippet, participants, count, unread, starred, hasAttachments, drafts, failed, folders, date}], total, page, pageSize}`. `q` understands `from:`, `to:`, `subject:`, `has:attachment`, `is:unread\|read\|starred`, `before:`/`after:YYYY-MM-DD` and words |
| GET | `/api/mail/threads/{threadId}?folder=` | the conversation's messages (marks them read) |
| GET | `/api/mail/messages/{id}` | `{id, threadId, addressId, folder}` |
| GET | `/api/mail/messages/{id}/html[?images=1]` | the HTML body as a page with no scripts (`sandbox`, `script-src 'none'`); pictures from the web only with `images=1`; header `x-rast-remote-images: 1` when it has some |
| GET | `/api/mail/messages/{id}/attachments/{index}` · `/raw` | an attachment · the whole message (`.eml`), as downloads |
| POST | `/api/mail/messages/action` | `{threadIds?, ids?, folder, action}`; `action` = `read`, `unread`, `star`, `unstar`, `archive`, `inbox`/`restore`/`notspam`, `trash`, `spam`, `delete` (from Trash and Spam only). Answers `{changed, before}`: `before` lists the messages' ids by the folder they were in |
| POST | `/api/mail/trash/empty` | `{box, folder:"trash"\|"spam"}` |
| POST | `/api/mail/send` | `{from:addressId, to[], cc[], bcc[], subject, text, html?, attachments:[upload], replyTo?, forwardOf?, draftId?}` → `{id, threadId}`; 50 recipients, 25 MB. The server's own addresses get it at once; others through SMTP (`status` `sending` → `sent`/`failed`) |
| POST | `/api/mail/messages/{id}/retry` | send a failed message again |
| POST · DELETE | `/api/mail/drafts` · `/api/mail/drafts/{id}` | keep the compose window (`draftId` updates) · throw a draft away |
| POST · DELETE | `/api/mail/uploads?name=` · `/api/mail/uploads/{token}` | a file for the compose window (raw body, `Content-Type`) → `{token, name, type, size}` |
| GET | `/api/mail/admin` | admin: domain, `sending` (`mode`: `off`\|`relay`\|`direct`, `queue`), `dkim`, `server` (settings, listener status, last mail, helper), `fetch` (IMAP mailboxes, no passwords), `hook`, SMTP (no password), receiving (Worker address, code, last mail), every address with holders and message counts |
| PUT | `/api/mail/admin/domain` · `/api/mail/admin/smtp` | admin: `{domain}` · `{host, port, security:"tls"\|"starttls"\|"none", username, password}` (saving chooses the SMTP service for sending; empty host turns it off; empty password keeps it) |
| PUT | `/api/mail/admin/sending` | admin: `{mode:"off"\|"relay"\|"direct"}`; `direct` makes a DKIM key when there is none |
| POST | `/api/mail/admin/sending/test` (also `/smtp/test`) | admin: `{to?}`: signs in to the SMTP service or checks outgoing port 25, then sends a test to `to` → `{ok, detail}` |
| POST | `/api/mail/admin/queue/{id}/now` · `/cancel` | admin: try a waiting message now, or stop trying |
| POST | `/api/mail/admin/dkim` | admin: a new DKIM key for the domain |
| GET | `/api/mail/admin/dns` | admin: `{domain, hostname, resolver, records:[{kind, name, value, purpose, found, state:"ok"\|"missing"\|"different"\|"info", note}]}` |
| PUT | `/api/mail/admin/server` | admin: RAST's SMTP server `{hostname, receive, port, bind, certPath, keyPath}`; restarts the listener |
| POST | `/api/mail/admin/server/port` | admin: allow ports below 1024 through the terminal helper (RAST restarts) |
| POST · PUT · DELETE | `/api/mail/admin/fetch[/{id}]` | admin: IMAP mailboxes `{host, port, security, username, password, folder, addressId, keepCopy, enabled, existing}` |
| POST | `/api/mail/admin/fetch/test` · `/fetch/{id}/check` | admin: sign in without saving (`{…, id?}` → `{ok, detail}`) · fetch now (→ the mailbox) |
| POST | `/api/mail/admin/hook/key` | admin: a new webhook key → `{key, url}`, shown once |
| POST | `/api/mail/admin/inbound/secret` | admin: a new secret for the Worker, shown once |
| POST · PUT · DELETE | `/api/mail/admin/addresses[/{id}]` | admin: `{localPart, displayName, members:[{kind:"user"\|"group", id}]}`; PUT also takes `enabled`; DELETE removes a shared address (or one whose account is gone) with its mail |
| POST | `/api/mail/inbound/hook/{key}` | **public**, for mail services: a raw message (`message/rfc822`), multipart or urlencoded form (Mailgun `body-mime`, SendGrid `email` + `envelope`) or JSON (Postmark `RawEmail`); `?to=` names the recipient when the body does not; `401` for a wrong key, `200 {delivered}` otherwise |
| POST | `/api/mail/inbound` | **public**, for the Cloudflare Email Worker: raw message body with `x-rast-mail-from`, `x-rast-mail-to`, `x-rast-mail-time`, `x-rast-mail-signature` (HMAC-SHA256 of `time\nfrom\nto\n` + body); 404 for an unknown address |

## Resource monitor

| Method | Path | Notes |
| --- | --- | --- |
| GET | `/api/monitor/snapshot` | latest sample: `{ts, host:{cpuPercent, cpuCores, cpuPerCore:[...], cpuModel, cpuMhz, physicalCores, loadAvg:[...], memoryUsed/Total, swapUsed/Total, memory:{used, cache, free, available, buffers, cached, shared, dirty}, processCount, uptimeSecs, os:{name, kernel, arch}}, disks:[{mount, filesystem, name, totalBytes, usedBytes, availableBytes, readOnly, removable}], diskIo:[{device, readBytesPerSec, writeBytesPerSec, readTotal, writeTotal, busyPercent, model}], network:{rxBytesPerSec, txBytesPerSec, rxTotal, txTotal, interfaces:[{name, rxBytesPerSec, txBytesPerSec, rxTotal, txTotal, rxErrors, txErrors, addresses}]}, temperatures:[{label, celsius, criticalCelsius}], processes:[{pid, name, user, cpuPercent, memoryBytes}], containers:[{id, name, cpuPercent, memoryBytes, memoryLimitBytes, memoryPercent, pids}], gpus:[...], components:[...]}`, `unavailable` + `reason` when sampling failed; `gpus` is described [below](#gpus). A disk that is mounted in several places is listed once, at its shortest folder; `readOnly` is the filesystem's own state, also when RAST itself may only read it. Fields a host cannot report are `null` or empty (no sensors in most virtual machines; `memory.buffers`/`cached`/`shared`/`dirty` and `diskIo` on Linux only) |
| GET | `/api/monitor/history?metric=cpu&points=120[&range=1h]` | `metric` is `cpu`, `mem`, `net`, `io` (disk read + write) or `gpu`; `range` is `live` (the default: the in-memory ring of the last hour), `1h`, `24h`, `7d` or `30d`; `points` (at most 1440) evenly averages the range down. Answers `{metric, range, intervalSecs, since, available, points:[...]}`; saved ranges come from the database (one row a minute, 15 minutes or hour), and `1h` joins saved minutes with the live ring. Points: `cpu` `{ts, value, max, load}`, `mem` `{ts, value (%), usedBytes, totalBytes, swapUsedBytes, swapTotalBytes}`, `net` `{ts, value, rxBytesPerSec, txBytesPerSec}`, `io` `{ts, value, readBytesPerSec, writeBytesPerSec}`. `gpu` is live only |
| GET | `/api/monitor/history?metric=gpu&points=60[&device=gpu0]` | the GPU history, see [below](#gpus) |
| GET | `/api/monitor/containers` | container resources (empty when Docker unavailable) |
| GET | `/api/monitor/programs` | administrators only; what the server's services, containers and accounts use, from their cgroups: `{available, items:[{sort, name, label, cpuPercent, memoryBytes, swapBytes, readBytesPerSec, writeBytesPerSec, tasks, limited}]}`, `sort` is `service`, `container`, `webapp` or `account`, `limited` says that [overload protection](OPERATIONS.md) holds it now. Rates are counted between two requests (the first one waits a moment); nothing is read while nobody asks. `available: false` without cgroup v2 |

Container inventory (names/ids/resources) is returned only to administrators
and accounts allowed to use Applications; other accounts receive
`containers: []` with `containersRestricted: true` — in REST responses and in
live `monitor` events, re-evaluated per sample. Disks exclude overlay,
container-runtime and virtual filesystems for everyone. The process list and
interface addresses are for administrators only: other accounts receive
`processes: []` with `processesRestricted: true`, and interfaces without
`addresses`.

Saved history lives in the `monitor_history` table (migration 0036): the
sampler adds every sample to per-minute, 15-minute and hourly buckets and
writes each bucket once it closes; minutes are kept 26 hours, 15-minute
buckets 8 days and hours 32 days, and older rows are pruned hourly. A
database write that fails is retried with the next one, so a short outage
loses no history.

### GPUs

`gpus` is always an array, empty on a server without a supported GPU. It lists
PCI display controllers driven by `nvidia`, `amdgpu`, `i915` or `xe`, in PCI
address order, with the ids `gpu0`, `gpu1`, … Display-only controllers,
`nouveau`, `radeon` and virtual GPUs are left out. Entry (trimmed, as an
administrator sees it):

```json
{"id": "gpu1", "pciAddress": "0000:01:00.0", "vendor": "nvidia",
 "label": "GeForce GTX 1660 Ti", "state": "awake", "source": "nvml",
 "loadPercent": 9, "encoderPercent": 6, "decoderPercent": 0, "engines": null,
 "memoryUsedBytes": 220200960, "memoryTotalBytes": 6442450944, "memoryShared": false,
 "temperatureC": 52, "powerWatts": 21.4, "clockMhz": 1455,
 "needs": null, "message": null}
```

- `vendor` is `nvidia`, `amd` or `intel`. `label` is the model, shortened.
- A value the device or driver does not offer is `null`. Integrated Intel GPUs report
  no temperature, power or video memory (`memoryShared` is `true` for the
  integrated GPU). Discrete Intel GPUs report a temperature and power where the
  kernel offers them; RAST computes the power from the energy counter. `engines` (`render`, `video`,
  `videoEnhance`, `copy`, in percent) comes from Intel GPUs only.
  `decoderPercent` comes from NVIDIA GPUs.
- `state`: `awake`; `idle` (resting, see below); `asleep` (runtime power
  management put the GPU to sleep; no value is read); `unavailable` (a driver
  version mismatch, a lost GPU or a driver that did not answer; `message` says
  which); `waiting` (no reading yet).
- `source`: `nvml` (NVIDIA), `pmu` (Intel engine counters), `sysfs` (values
  RAST reads itself) or `null`.
- NVIDIA and Intel load come from the GPU metrics unit through the root
  helper ([TERMINAL.md](TERMINAL.md#gpu-metrics)). AMD values and Intel's
  clock come from `/sys`, read by RAST. When the unit has no sample, `needs`
  says why: `helper` (the root helper is off), `helper-restart` (the helper
  predates GPU metrics) or `unit` (the unit has no sample or could not open a
  counter), with the reason in `message`. The other values stay.
- A GPU that reads idle twice in a row rests: RAST stops reading it for 30
  seconds, so that it can sleep, and shows `idle`. New load can show up to 30
  seconds late. A GPU that sleeps is not read until it wakes.
- Every account with Resource Monitor access sees the values, `id`, `vendor`,
  `memoryShared` and `source`. Other accounts get `label` as "NVIDIA GPU",
  "Intel GPU" or "AMD GPU" (numbered when a vendor repeats, "NVIDIA GPU 2"),
  no `pciAddress`, and `null` for `needs` and `message`. Redaction applies to
  the REST snapshot and to every `monitor` event.
- `components` has `{"id":"gpu","name":"GPU metrics",…}` when `gpus` is not
  empty: `ok` with "2 GPUs", or `warning` with the `needs` message. For
  accounts that are not administrators `detail` is `available`, `partial` or
  `unavailable`.

`GET /api/monitor/history?metric=gpu&points=60` answers every GPU:

```json
{"metric": "gpu", "intervalSecs": 5, "retention": 720, "available": true,
 "devices": [{"id": "gpu0", "vendor": "intel", "label": "UHD Graphics 630",
   "points": [{"ts": 1796529600000, "value": 4.1, "state": "awake", "loadPercent": 4.1,
               "encoderPercent": 0.0, "memoryUsedBytes": null,
               "temperatureC": null, "powerWatts": null}]}]}
```

- `device=gpuN` (`gpu` and one or two digits, only with `metric=gpu`; 400
  otherwise) answers one GPU: `{metric, device, intervalSecs, retention,
  available, vendor, label, points}`. A well-formed id without a GPU answers
  200 with `available: false` and `points: []`.
- `value` is `loadPercent`, or 0 while the GPU is idle, asleep or unknown, so
  a chart always gets a number.
- Without GPUs the answer is 200 with `available: false` and `devices: []`.
- The history is in memory: 720 points per GPU, up to 16 GPUs. A GPU that
  leaves the server loses its points. `label` follows the same rule as the
  snapshot.
- Access is the same as for the other monitor routes.

Live updates: `GET /api/events` (SSE). Events: `monitor` (every interval),
`job.queued|start|progress|done|failed|cancelled`, `notice`.
Each event has `event: <kind>`, `data: {...}`; include `id` for `Last-Event-ID`.

## Alerts (admin; Control Panel → Alerts)

| Method | Path | Notes |
| --- | --- | --- |
| GET | `/api/alerts` | `{settings, active:[{key, title, severity, since, notified}], delivery:{email}, mail:{domain, sending, from}, docker, tickSecs}`; `email` is the last attempt `{at, ok, detail}` or `null` |
| PUT | `/api/alerts` | the whole `settings` object (below); answers like `GET`. Audited as `alerts.update` without addresses |
| POST | `/api/alerts/test` | a `settings` object, saved or not: sends one test alert to the caller's notifications and to the email it turns on. Answers `{email}`, `{at, ok, detail}` or `null`. Audited as `alerts.test`. One test per 10 seconds (`429` with `Retry-After` otherwise) |

`settings`: `{enabled, cpu:{enabled, percent, minutes}, memory:{…},
disk:{…}, containers:{enabled, minutes, ignore:[name]}, cooldownMinutes,
notifyResolved, email:{enabled, to:[address]}}`; other fields, such as the
`webhook` an earlier RAST saved, are left out.
`percent` is 10–99; `minutes` is 1–1440 for CPU and memory and 0–1440 for
disks and containers; `cooldownMinutes` is 5–10080; at most 10 recipients and
100 ignored containers. Email goes through RAST's Mail from the personal
address of the administrator who last saved the settings (a copy stays in
their Sent folder; the audit action is `alerts.email`). Chat apps and
webhooks are RAST Pro's Channels, which read these alerts over host API 18
(`GET /v1/alerts`, see APP-PACKAGES.md). The rules' memory is kept in the settings
table (`alerts.state`) across restarts. With the container rule on, Docker not
answering for the rule's minutes is an alert with key `docker`. Changes and
alert state publish `alerts.changed` (Admin).

## Overload protection (admin; Control Panel → Overload protection)

| Method | Path | Notes |
| --- | --- | --- |
| GET | `/api/overload` | `{enabled, status, detail, pressure, holds:[…], recent:[…], never:[{program, label}], free:[{program, label, until}]}` (below) |
| PUT | `/api/overload` | `{enabled, never:[program], free?:[program]}`; at most 100 programs. `free` names those that were let go on and keep the rest of their hour (left out: all of them). Answers like `GET`. Audited as `overload.update` |
| GET | `/api/overload/programs` | `{items:[{program, label, memory}]}`: what runs now, the biggest first, without what is always left alone |
| POST | `/api/overload/holds/{id}` | `{action}`: `end` (the one program; 400 when it is the service itself), `restart` (its service or container), `free` (lift the limit for an hour, or until nothing is left) or `never`. Answers like `GET`; 404 when the limit is over. Audited as `overload.<action>` |

- `program` is `{sort, name}`: `service` (`mysql.service`), `container` (its
  name), `webapp` (its id, whatever the release) or `account` (a uid of the
  server).
- `status`: `on`, `off`, `starting`, `helper` (the root helper is off),
  `unsupported` or `trouble`, with `detail`. `pressure: false` means that the
  kernel keeps no record of waiting programs, so disks are not watched.
- A hold: `{id, program, label, who, kind, way, since, used, limit, processes,
  ending, canEnd, canRestart}`. `kind` is `memory`, `disk`, `processor` or
  `processes`; `way` is `ceiling`, `paused`, `slowed`, `yields` or `counted`.
  `used` and `limit` are bytes, bytes per second, hundredths of a percent of
  the processor, or processes.
- `recent` holds the last 30 that are over: the same fields with `at`, `total`
  (the server's memory) and `over:{at, what, by}`; `what` is `eased`, `gone`,
  `killed`, `freed` or `ended`. `{crowded: true, biggest:[[label, bytes]]}` is
  a memory that several programs filled together.
- The first time in an hour that a program is held, administrators get an
  alert the ways Alerts sends them (key `overload:held:<kind>:<name>`), and
  the activity log an `overload.limit`. The account whose terminal or app a
  container is gets a notification of its own. Changes publish
  `overload.changed` (Admin).

## Backup Center (admin; read-only grant sees status metadata)

Archives contain the account database (password/session hashes), the server
master key, configuration and optionally every user's files, so downloading,
the restore guide and every mutation are administrator-only regardless of
group grants. A read-only `backup` grant receives status metadata only:
`fileName`, `sha256` and `note` are empty, `error` is generic and
`downloadable` is `false`.

| Method | Path | Notes |
| --- | --- | --- |
| GET | `/api/backups?page=` | `{items:[{id,fileName,sizeBytes,sha256,scope:[],status,note,scheduled,createdAt,finishedAt,error,downloadable}], total, summary:{totalBytes, newest:{at, sizeBytes}, failure:{at, error}}}`; `scheduled` is `true` for one the schedule made, `newest` the latest good one, `failure` the latest attempt when it failed (else `null`) |
| POST | `/api/backups` | `{scope:["db","config","users","apps"], note?}` → `{jobId}` |
| DELETE | `/api/backups/{id}` | delete archive |
| GET | `/api/backups/{id}/download` | streamed archive (admin only, audited as `backup.download`) |
| GET | `/api/backups/schedule` | `{enabled, frequency, timeOfDay, weekday, retentionCount, scopes, lastRunAt, nextRunAt}`; `retentionCount` counts backups the schedule made: those a person made stay until somebody deletes them |
| PUT | `/api/backups/schedule` | update schedule |
| POST | `/api/backups/{id}/verify` | integrity check |
| GET | `/api/backups/restore-guide?backupId=` | `{steps:[...], warning, rollback}` (admin only); user files are restored into the storage roots, never `/` |

## App Center (admins and granted groups)

Verified runtimes installed side by side under `<data_dir>/packages/`.
App Center is for administrators and the members of groups granted the
`packages` application (`allow`); everyone else gets 403. Both may check,
install, update, change the default, remove, uninstall, cancel package jobs and
edit consumers (`canManage:true`); approving a new GitHub source stays
administrator-only. Every mutation is audited (`package.install`,
`package.update`, `package.reinstall`, `package.activate`, `package.remove`,
`package.uninstall`, `package.consumer_*`, `package.source_approve`,
`package.catalog_check`, `job.cancel`). Installs and updates run as jobs
(`job.*` events with kind `package.install|update|reinstall`, delivered to
every account that may open App Center); `POST /api/jobs/{id}/cancel`
stops one until its files are moved into place (progress message `Moving into
place`), after which it finishes.

| Method | Path | Notes |
| --- | --- | --- |
| GET | `/api/packages` | `{catalog:{url,name,official,keyId,officialKey,sequence,generatedAt,expiresAt,checkedAt,lastAttemptAt,nextCheckAt,intervalMinutes,checking,stale,expired,lastError,unreachable}, host:{os,arch,target,libc,glibcVersion,kernel,rastVersion}, shell:{enabled,installed,active,profile,binDir,syncCommand,system:{enabled,linked,pending,displaced,directory,watcher}}, counts:{all,installed,updates,updatesReady}, canManage, apps:[{id,name,description,installed,removable}], packages:[PackageView]}`. `PackageView.system` is the runtime the operating system already has (`{command,path,realPath,version,versionCommand,output,source:"apt"\|"snap"\|"manual",sourcePackage,onPath,displaced,detectedAt}`, `displaced` while a manual install is moved aside for the system-wide link; the version is read by running the command, confined), `terminal` what a login shell runs (`{command,source:"package-center"\|"system",version,path}`); an update with `fromSystem: true` installs a newer version of the system runtime's release line next to it. `installed` counts system runtimes. `PackageView.hostService` is the server's own copy of the service an app is for, such as its MySQL beside the `mysql` app (`{name,path,version,source,sourcePackage,running,port,update,automaticUpdates,detectedAt}`; `update` is a newer version apt has ready, `automaticUpdates` whether the server installs updates by itself); `counts` include it. Without one, `hostOffer` is the version apt would install (`{name,version,package}`). `hostJob` is the id of the job that installs or updates it now, `hostResult` how the last one went (`{ok,message,at}`, since RAST started; administrators only) |
| GET | `/api/packages/{id}` | `{package: PackageView, jobs:[{jobId,packageId,version,action,status,progress,total,message,error,username,createdAt,finishedAt}]}`; `message` of a finished job is a summary (`Installed and verified Go 1.26.11 · RAST default`) |
| POST | `/api/packages/check` | fetch and verify the signed catalog now (also looks for new releases of imported packages) → `{catalog}`; a refused catalog keeps the last verified one and reports `lastError`/`stale`; `unreachable: true` means that the last try got no answer at all (no connection), rather than one that was refused |
| POST | `/api/packages/{id}/install` | `{version, makeDefault?}` → `{jobId}`; only versions of the verified catalog that are compatible with this host; 503 while the catalog is expired |
| POST | `/api/packages/{id}/update` | `{version?, makeDefault?}` → `{jobId}`; without `version`: newest compatible version of the default's channel (without a default: of the system runtime's release line). Installs next to the current version, which stays for rollback. Without `makeDefault`, the first App Center version becomes the default unless the system already provides the command |
| PUT | `/api/packages/{id}/default` | `{version}` → `{ok, activation:{shims,conflicts}}`; switches `runtimes/<id>/current` and the `bin/` shims atomically. `{system: true}` goes back to the system's runtime: removes `current` and the shims, keeps the installed versions (400 without a system runtime on PATH, 409 while consumers follow the default) |
| DELETE | `/api/packages/{id}/versions/{version}?confirm={version}` | `confirm` must repeat the version; the default and pinned versions are refused (409) |
| DELETE | `/api/packages/old-versions` | remove what updates of apps left behind → `{jobId}` (job kind `package.tidy`; its result is `{removed, bytes, inUse, message}`). Every app keeps the version in use and the one that was in use before it; runtimes (several are used side by side), pinned versions and versions a container has mounted stay. From then on RAST looks for them once a day and removes them by itself, as on servers that had none. Until then, and while the job runs, the overview has `oldVersions: {versions, bytes, apps, jobId?}`. A second call while the job runs answers with the same `jobId` |
| DELETE | `/api/packages/{id}?confirm={id}` | uninstall: removes every installed version, `current` and the `bin/` shims (the system's own runtime, if any, is used again). `confirm` must repeat the id; 409 while any consumer uses the package, 404 when nothing is installed |
| POST | `/api/packages/apps/{id}/install` | install one of RAST's optional apps again (`applications` = Docker, `backup` = Backup Center) → `{ok, changed, apps}`; 400 for built-in apps, 404 for unknown ids. For `applications` the answer also has `docker`: `{ready: true}` when the server has Docker, else `{ready: false, jobId}` (an administrator's Install also starts the `docker` server component below) or `{ready: false, error}` (App Center managers who are not administrators, or a refusal) |
| POST | `/api/packages/components/{id}/install` | administrators: add what a server component is missing (`libreoffice`: Writer, Calc and Impress for RAST AI's documents as pages) with apt from the server's Ubuntu sources (also `fail2ban`, `ufw`, and the CPU's `intel-microcode` or `amd64-microcode`, offered on Control Panel → Security; they also send `security.changed`) → `{jobId}` (job kind `package.component`, `package.changed` with `packageId: "component:<id>"`). The root terminal helper starts apt in a unit of its own (`rast-component-<id>`, `--no-install-recommends`, in the build already there: `-nogui` or not); the job shows apt's last line and checks the parts are there when it ends. 403 for others (App Center groups included), 404 for unknown ids, 409 when it is complete or another install runs. `GET /api/packages` lists them as `components`: `{id, name, summary, about, usedBy, parts:[{id,label,installed}], installed: all\|some\|none, version, packages, canInstall, jobId, publisher, from}`. **`docker`** (listed first; `publisher` and `from` say where it comes from) adds Docker Engine, the Compose v2 plugin and `rast-worker.service`: the helper writes a fixed script and the worker unit to `/run/rast-docker-setup` and runs it in `rast-component-docker`. It keeps whatever Docker is there; otherwise it installs Ubuntu's `docker.io` + `docker-compose-v2`, or Docker's own repository (`docker-ce`, `docker-compose-plugin`; Debian, Fedora, RHEL family, Ubuntu without them; the key's fingerprint is checked when `gpg` is there), or openSUSE's/Arch's `docker` + `docker-compose`. It then enables `docker.service`, creates `rast-worker` (group `rast`, member of `docker`; the web server is never added), writes the worker unit if missing and its peer-uid drop-in (plus data-dir and config drop-ins when they are not the defaults), sets `docker_enabled = true` in the configuration file and starts the worker. When `docker_enabled` was off, RAST restarts itself a few seconds after the job (`result.restarting`). It refuses when `RAST_DOCKER_ENABLED=false` is in RAST's environment or RAST runs without a configuration file |
| POST | `/api/packages/services/{id}/install` · `/api/packages/services/{id}/update` | administrators: the service an app is for, on the whole server (`{id}` = `mysql`). `install` puts it there with apt, `update` saves every database in `/var/backups/rast-mysql/` and then updates it with apt → `{jobId}`; the job's result is `{service,message,version,backup}`. 409 while one runs, without an update, or when the server already has it; needs RAST's root helper. See [MYSQL.md](MYSQL.md#the-servers-own-mysql) |
| DELETE | `/api/packages/apps/{id}?confirm={id}` | uninstall an optional app → `{ok, changed, apps}`: it disappears from every desktop and its API answers 403 for every account, administrators included. Data, containers and backup schedules stay. `confirm` must repeat the id. Both calls publish `access.changed` (`reason: app_installed\|app_uninstalled`, `appId`) and `package.changed` (`reason: app`) and are audited (`package.app_install`, `package.app_uninstall`) |
| POST | `/api/packages/consumers` | `{name, packageId, version\|null, description?}`; `null` follows the default, a version pins it (and protects it from removal) |
| PUT / DELETE | `/api/packages/consumers/{id}` | edit / delete a consumer |
| POST | `/api/packages/github/inspect` | `{url}` (repository or release link) → `{inspectionId, repo, repoUrl, release, manifest, manifestSha256, checks:[{label,status,detail}], official, sourceApproved, sourceApprovedBy, hostTarget, compatible, reason, artifact, alreadyInstalled, expiresAt}`; nothing is installed |
| POST | `/api/packages/github/install` | `{inspectionId, approveSource, makeDefault?}` → `{jobId}`; `approveSource: true` is administrator-only (403); pinned to the inspected release and digests (inspection valid 30 minutes). Ownership is checked again: 409 when the id belongs to another source, repository or publisher, to the official catalog, or the package provides an official command name; 503 when no verified catalog is loaded or the kernel lacks Landlock. The source approval is recorded only once the install is queued |

`PackageView`: `{id, name, description, homepage, license, publisher:{id,name,url}, packageType, official, source, sourceRepo, inCatalog, verification:{label,detail}, installed:[{version,revision,channel,isDefault,status,path,executables:[{name,path}],bundled,target,artifact,sizeBytes,installedAt,installedBy,checkOutput,pinnedBy,releaseTag}], defaultVersion, defaultExecutables, latest, versions:[{version,revision,channel,channelLabel,channelStatus,compatible,reason,prerelease,targets,artifact,bundled,extensions,executables,installedRevision,releaseDate,notes}], unsupported:[{version,reason}], updates:[{from,to,channel,replacesDefault,revision}], detected:[{version,channel,state,detail,detectedAt,source,releaseUrl}], updateState: none|detected|ready, unavailableReason, consumers:[{id,name,packageId,version,followsDefault,effectiveVersion,executables,description,createdBy,updatedAt}], activeJob}`.
`updates` are verified versions ready to install; `detected` are new upstream
versions the catalog announces while its workflow verifies them (not
installable). Manifest format: [`rast-package.schema.json`](rast-package.schema.json).

## Activity logs

| Method | Path | Notes |
| --- | --- | --- |
| GET | `/api/logs?page&perPage&actor&action&prefix&result&from&to&q&before` | admin sees all, users see their own. `prefix`: beginnings of actions, comma-separated (`file.,share.`); `result=problem`: everything that did not work out; `before=<createdAt>:<id>`: only entries older than that one (the next piece of a list that grows at the top) |
| GET | `/api/logs/actions` | filter options |
| GET | `/api/logs/export` | CSV download, with the same filters |

## Jobs

| Method | Path | Notes |
| --- | --- | --- |
| GET | `/api/jobs?page&perPage&status` | own jobs (admin: all) |
| GET | `/api/jobs/{id}` | `{id, kind, status, progress, total, message, result, error}` |
| POST | `/api/jobs/{id}/cancel` | cooperative cancellation → `{ok, cancelRequested}` (`false` when the job already finished); the owner, an administrator, or for package jobs any App Center manager |

## System & settings (admin)

| Method | Path | Notes |
| --- | --- | --- |
| GET | `/api/system/info` | host, server, counts, database, storage, and `serverId`: the server's own ID, which a package's license names (admin) |
| GET | `/api/system/components` | component health list (admin) |
| GET | `/api/settings` | control panel settings |
| PATCH | `/api/settings` | `{siteName?, loginMessage?, auditRetentionDays?, trashRetentionDays?, defaultQuotaBytes?}` |
| GET | `/api/settings/storage` | storage dirs, usage, shares |

## Security (admin; Control Panel → Security)

| Method | Path | Notes |
| --- | --- | --- |
| GET | `/api/security/firewall?fresh=1` | through the root helper (one fixed read-only script): `{checkedAt, helper, helperError?, backend:"ufw"\|"firewalld"\|"iptables"\|"nftables"\|null, active, ufw:{active, incoming, outgoing, routed, logging, rules:[{to, action, from, comment, v6}]}, firewalld, iptables/ip6tables:{policies, rules, chains, raw, filter:[chain], nat:[chain] (IPv4 only), natRaw}, nftables, fail2ban:{installed, running, enabled:bool\|null, jails:[{name, currentlyFailed, totalFailed, currentlyBanned, totalBanned, banned, bannedMore, bantime, findtime, maxretry, ignoreip}], settings:{ssh, maxRetry, findMinutes, banMinutes, ignore}, managed}, blocked:{total, hours:[{ts, count}×24], sources, ports, recent}, ssh:{total, sources}, ports:[{proto, port, addresses, process, exposure:"open"\|"limited"\|"blocked"\|null, exposureDetail}], localPorts, truncated, installing:{fail2ban, ufw}}`; a chain is `{name, policy, builtin, owner:"ufw"\|"docker"\|"fail2ban"\|"tailscale"\|"kubernetes"\|"libvirt"\|null, references, rules:[{spec, target, jump, protocol, source, destination, inInterface, outInterface, ports, sourcePorts, states, comment, extra}]}` read from `iptables -S`; `installing` holds the job ids of fail2ban / ufw installs running now; `settings` are RAST's own fail2ban settings (`managed`: RAST wrote `/etc/fail2ban/jail.d/rast.local`), else what the running sshd jail uses; answers within 10 s share one look unless `fresh=1` |
| GET | `/api/security/advisor` | `{checkedAt, checks:[{id, status:"danger"\|"warn"\|"info"\|"ok", title, detail, fix:{label, tab, section, app, install, jobId}\|null}]}`, the most pressing first; `fix` names a Control Panel page, an app, or a server component to install |
| GET | `/api/security/ports?fresh=1` | `{checkedAt, helper, helperError?, firewall:"ufw"\|"ufwOff"\|"other"\|"none", guard, net:{lan:[{interface, network}], tailscale, uplinks, public}, ports:[{proto, port, name, program, container, listening, local, passing, docker, access:{network, tailscale, everyone}, allowed, onlyTailscale, others:[{from, comment}], ruled, care:"ssh"\|"rast"\|"web"\|null, fixed}], pending, installing}`; `access` is who reaches the port now, `allowed` who the rules let in, `fixed` why it cannot be changed here; `guard` is false when the server cannot undo a change by itself, and then nothing is changed |
| POST | `/api/security/ports/access` | `{proto, port, access:{network, tailscale, everyone}, name?, dropOthers?, preview?}` → the new report, with `pending` (audited as `security.ports.access`); `dropOthers` also removes rules for particular addresses; `preview` changes nothing and answers `{preview:{commands, you}}`, `you` when the caller seems to use this port |
| GET | `/api/security/domains` | `{domains:[{domain, label, address, port, tls, who:"everyone"\|"accounts"\|"network", enabled, state:"waiting"\|"insecure"\|"live", detail, dns, record, running, createdAt, checkedAt}], others:[{domain, kind:"rast"\|"app"\|"tunnel", to, state}], programs:[{port, name, local}], tunnel, ways, listening, cloudflare, rast}`; every change below answers it again |
| POST | `/api/security/domains` | `{domain, port, label?, who}`: a name for a program on this server (audited as `security.domains.add`); RAST's own ports and names in use are refused (409) |
| PATCH | `/api/security/domains` | `{domain, port?, label?, who?, enabled?}` |
| POST | `/api/security/domains/remove` · `/check` · `/record` | `{domain}`: remove it · look where it leads now · make its DNS record at Cloudflare (`made`: false when it was there; a record is only added) |
| GET | `/api/security/domains/zones` | `{zones}`: domains whose names lead here with a DNS record alone |
| POST | `/api/security/domains/cloudflare` | `{token}`: the Cloudflare token RAST makes records with, kept encrypted (empty: forget it) |
| GET | `/api/domains/enter?domain=&to=` | every account: a ticket for a domain made for accounts, then back to `to` there. The domain trades the ticket (once, within a minute) for a cookie that ends with the RAST session; `/?enter=&to=` is the way in for people who are not signed in |
| GET | `/api/security/guard` | `{pending:{secondsLeft, changes}\|null}`: a firewall change waiting for an answer. Every change to ufw or to a container's port, `/firewall/…` included, returns by itself after 60 seconds: a systemd timer that is set before the change puts the old rules back |
| POST | `/api/security/guard/keep` · `/undo` | `{anyway?}`: keeps the changes (409 when the rules would turn the caller's address away from RAST, unless `anyway`; 409 when the time was up) · puts the old rules back now |
| POST | `/api/security/fail2ban/unban` | `{jail, ip}` → the new report (audited as `security.fail2ban.unban`) |
| POST | `/api/security/fail2ban/ban` | `{jail, ip}`: bans an address in a running jail (never 127.0.0.1, ::1 or your own address) → the new report (audited as `security.fail2ban.ban`) |
| POST | `/api/security/fail2ban/service` | `{enabled}`: `systemctl enable --now` / `disable --now fail2ban` through the root helper → the new report (audited as `security.fail2ban.service`) |
| PUT | `/api/security/fail2ban/settings` | `{ssh, maxRetry:1–100, findMinutes:1–10080, banMinutes:0–525600 (0 = for good), ignore:[address or network, ≤50]}` → written to `/etc/fail2ban/jail.d/rast.local` (the file before is kept as `rast.local.rast-before` and put back when `fail2ban-client -t` refuses the new one), then `fail2ban-client reload` → the new report (audited as `security.fail2ban.settings`) |
| GET | `/api/security/certificates` | `{warnDays, criticalDays, checkedAt, nextCheckAt, checking, items:[{key, host, port, sources, custom, hidden, status:"ok"\|"warning"\|"critical"\|"expired"\|"untrusted"\|"error"\|"pending", daysLeft, result:{checkedAt, address, error, trusted, trustError, subject, issuer, notBefore, notAfter, names, namesMore, serial, fingerprint, protocol}}], hidden:[…]}`; domains come from `public_url`, `/etc/cloudflared/config.yml`, nginx, Apache and Caddy, plus the ones added here |
| POST | `/api/security/certificates` | `{host, port?}` (a domain, `domain:port`, an `https://` address or an IP) → added and checked, answers the view |
| POST | `/api/security/certificates/check` | `{}` checks every domain in the background (`checking: true`, then `security.changed`); `{host, port}` checks one and answers when done |
| POST | `/api/security/certificates/remove` · `/restore` | `{host, port}`: an added domain is removed, a detected one hidden · shown again |
| PUT | `/api/security/certificates/settings` | `{warnDays}` (1–90, default 14) |
| POST | `/api/security/firewall/enable` | `{enabled}`: `ufw --force enable` / `ufw disable` through the root helper → the new report (audited as `security.firewall.enable`) |
| POST | `/api/security/firewall/rules` | `{action:"allow"\|"deny"\|"reject"\|"limit", port?, proto?:"any"\|"tcp"\|"udp", from?, interface?, comment?}` → an inbound ufw rule (`ufw <action> in [on IFACE] from FROM to any [port P] [proto X] [comment C]`); ports `22`, `80,443`, `8000:8100` (a list or range needs tcp or udp), `from` an address or network; comment ≤ 80 characters without quotes → the new report |
| POST | `/api/security/firewall/rules/delete` | `{spec}` as in `ufw.added[].spec` (a line of `ufw show added` without `ufw `); deleted only when that exact rule still exists (else 400 "That rule changed meanwhile") → the new report; rules are audited as `security.firewall.rule.add` / `.delete` |
| GET | `/api/security/policy` | `{policy:{idleLogoutMinutes, clearSessionsOnStart, lockoutEnabled, lockoutAttempts, lockoutMinutes, autoBlock, blockAttempts, blockWindowMinutes, blockDays, firewallNotify}, requireTwoFactor, sessionTtlHours, secureCookies, publicUrl, trustedProxies, trustForwardedHeaders, cpu:[{name, status, tone}], kernelMitigations, microcode:{component:"intel-microcode"\|"amd64-microcode", installed, jobId}\|null}` |
| PUT | `/api/security/policy` | any of the policy fields, plus `requireTwoFactor:"off"\|"admins"\|"all"` (requiring it needs 2FA on your own account first) → the view; limits: idle 0–1440 min (0 = never), lockout 3–50 attempts / 1–1440 min, auto block 3–100 attempts within 1–1440 min for 0–365 days (0 = for good) |
| GET | `/api/security/autoblock` | `{blocked:[{value, addedAt, expiresAt, source:"auto"\|"manual", note, addedBy}], allow:[…]}` |
| POST | `/api/security/autoblock` | `{list:"block"\|"allow", value, note?, days?}` (an address or a network up to /8 or /16 for IPv6; your own address and this machine are refused for the block list) → the lists |
| POST | `/api/security/autoblock/remove` | `{list, value}` → the lists |

RAST looks at the firewall every 5 minutes and tells administrators when it or
fail2ban stops (and when it is back); it checks certificates every 6 hours and
tells them once per step when one enters the warning window, 3 days, expires,
is not trusted, or fails two checks in a row. Everything is kept in `settings`
(`security.*` keys).

Auto Block counts failed sign-ins (unknown account, wrong password, wrong
2-factor code) per address; once an address reaches the limit within the
window, every request from it gets `403 {"error":{"code":"blocked"}}` until the
block runs out. Addresses come from `trusted_proxies` / `X-Forwarded-For` like
the audit log, this machine is never blocked, and the allow list wins over the
block list. `GET /api/auth/me` carries `idleLogoutMinutes` (0 for app windows
on the server): the desktop signs out after that long without input.

## Network (admin; Control Panel → Network)

| Method | Path | Notes |
| --- | --- | --- |
| GET | `/api/network` | read-only: `{checkedAt, hostname, searchDomains, gateways:[{family:"ipv4"\|"ipv6", address, interface, metric, protocol}], dns:[{address, interface, source}], dnsSource, proxy:[{name, value, from}], manager:"netplan"\|"NetworkManager"\|"systemd-networkd"\|null, configFiles, interfaces:[{name, kind:"ethernet"\|"wifi"\|"vpn"\|"bridge"\|"bond"\|"vlan"\|"docker"\|"container"\|"virtual"\|"loopback", state:"connected"\|"disconnected"\|"off", operstate, mac, mtu, speedMbps, addresses:[{family, address, prefix, dynamic, scope}], dhcp, master, altNames, driver, vendor, model, networkFile, wifi:{ssid, signalDbm, frequencyMhz, rxBitrate, txBitrate}, rxBytes, txBytes}], routes, routes6:[{destination, gateway, interface, protocol, scope, metric, source, linkDown, kind}], problems}`; answers within 2 s share one look |

RAST reads `/sys/class/net`, resolv.conf, `/etc/environment` and
`networkctl` itself; addresses, routes and Wi-Fi come from `ip -j` and `iw`,
through the root helper (one fixed read-only script) where `rast.service`
keeps netlink closed. The netplan files are listed by name only. Proxy
passwords show as `•••`.

## Chunked uploads (large files behind proxies)

Cloudflare and some reverse proxies cap a single request body (100 MB on the
Cloudflare free plan). Clients split larger files into `chunkSize` pieces:

1. `POST /api/files/upload/init` reserves quota and returns `chunkSize`/`expiresAt`.
2. Send chunks sequentially with `POST /api/files/upload/chunk?uploadId=..&offset=..`
   (raw body, `Content-Length` required; offset must equal bytes received so far).
3. `POST /api/files/upload/complete?uploadId=..` atomically moves the temp file
   into place, commits the quota usage and returns the file entry.
4. `DELETE /api/files/upload?uploadId=..` cancels and releases the reservation.

Sessions expire after 24 hours (stale temp files and reservations are cleaned
up automatically); only the initiating user may write to or complete an upload.


## Appearance (per user)

Every account has its own wallpaper and theme, stored server-side in SQLite.
Uploaded wallpapers are private: only the owner can read or delete them.

| Method | Path | Notes |
| --- | --- | --- |
| GET | `/api/appearance` | `{theme, accent, wallpaper:{kind,builtinId,uploadId,color,fit,position,overlay}, widgets:[{id,x,y}], widgetsCustomized, taskbarPins:[appId], taskbarPosition, desktopIcons:[{id,col,row}]\|null, desktopShortcuts, uploads:[{id,width,height,sizeBytes,mime,createdAt,url}], limits:{maxBytes,maxUploads}}` |
| PUT | `/api/appearance` | `{theme?, accent?, wallpaper:{kind?,builtinId?,uploadId?,color?,fit?,position?,overlay?}, widgets?:[{id,x,y}], taskbarPins?:[appId], taskbarPosition?, desktopIcons?:[{id,col,row}]\|null, desktopShortcuts?}` (partial merge: omitted fields keep their saved value; `widgets`, `taskbarPins` and `desktopIcons`, when present, replace the whole list; concurrent updates are serialised). `desktopIcons` is the account's desktop layout: grid cells from the top left (0–63), at most 64 icons, one per cell and app id; `null` means the default layout (every app the account may open, in order); `[]` is an empty desktop. `taskbarPosition` is the taskbar's screen edge: `bottom` (default), `top`, `left` or `right`. `desktopShortcuts` (default `false`) is set once the desktop's apps were written as shortcut files into the account's `/Desktop` folder; the desktop then shows that folder instead of `desktopIcons` |
| GET | `/api/appearance/wallpapers` | owner-only list of uploaded wallpapers |
| POST | `/api/appearance/wallpapers` | raw image body (`image/jpeg`, `image/png` or `image/webp`, max 10 MiB, Content-Length required) -> created upload; validated by magic bytes and dimensions |
| GET | `/api/appearance/wallpapers/{id}` | streamed image, owner only (`404` for every other account, including admins, also when revalidating); `Cache-Control: private, no-cache` + ETag, so a shared browser never reuses a previous account's image without the owner check |
| DELETE | `/api/appearance/wallpapers/{id}` | deletes the file; if it is the active wallpaper the account falls back to the default built-in |
| POST | `/api/appearance/reset` | reset wallpaper to defaults (theme, accent, widgets, taskbar pins, taskbar position and desktop icons are kept) |

Allowed values: theme `light|dark|system`, accent `ocean|forest|teal|sage|amber|terracotta|rose|plum|indigo|graphite`, kind `builtin|upload|color`,
fit `cover|contain|center`, position `center|top|bottom|left|right|top-left|top-right|bottom-left|bottom-right`,
overlay `0..60` (percent), built-in ids `alpine-dawn|forest-mist|coastal-calm|desert-dusk`,
colors `#RRGGBB`. Limits: 10 MiB per image, 20 images and 100 MiB total per user.
Widgets: ids are an app's widgets, `<appId>:<name>` (lowercase letters,
digits and `-`; for example `files:usage`, `mail:inbox`,
`applications:containers`, `backup:status`, or a package app's own), plus
Resource Monitor's `health|cpu-memory|storage|network`; each at most once, at
most 12;
`x`/`y` are the card's preferred position as fractions (`0..1`) of the free
desktop area, so the layout scales with the browser and cards stay on screen
(rounded to 4 decimals; malformed ids or out-of-range values are `400`).
Widgets of apps the account cannot open now are kept but not shown.
Installing an app adds its install widgets (built-in Docker and Backup
Center, or a package's `addOnInstall` widgets) to every account's list, and
uninstalling it removes the app's widgets; both publish `appearance.changed`
(`{reason: "widgets", appId}`, without `appearance`) to the accounts whose
list changed.
`widgetsCustomized` is `false` until the account saves a widget list (any
`widgets` value, including `[]`); until then the desktop shows System Health and
CPU & Memory when the account may use Resource Monitor.
Taskbar pins: application ids (`files|applications|monitor|backup|logs|controlpanel`)
in taskbar order, each at most once; `[]` means nothing pinned. Every account
starts with `["files","monitor","controlpanel"]`. Pins for applications the
account cannot open are kept but not shown.
Theme, accent, wallpaper, widgets and taskbar pins survive restarts, logout/login and browser changes;
the client keeps only a small per-user paint cache that is cleared on sign-out.
Every successful change publishes an `appearance.changed` event to the owner's
other sessions (`{reason, originSessionId, appearance}`).

## Desktop session (per user)

The windows an account has open. The desktop saves the session shortly after
every change (opening, moving, resizing, minimizing, maximizing, snapping,
focusing, closing, an app moving to another folder or page) and right away
when the page is hidden or closed. It opens the same windows when it starts,
so a reload, another tab or another device shows them again. Phones show every
window full screen but keep the desktop places. Each account reads and writes
only its own session; deleting the account deletes it.

Pages that are open at the same time stay in sync: every save is published to
the account's pages as a `desktop.session` event (`{session, updatedAt,
origin}`), and they open, move, restack and close windows to match. Pages that
are looked at together are connected with each other besides (`GET
/api/desktop/live`): they show each other's pointers, windows on their way and
text as it is typed.
`updatedAt` is the session's version and grows with every save, even two in
the same millisecond. A page sends a random id of its own in the
`X-RAST-Desktop` header (1–64 letters, digits, `-` or `_`; echoed as `origin`,
otherwise `null`) and ignores its own saves. A page shows a session only when
it is newer than the one it has, and loads the session again after its
realtime stream was interrupted.

| Method | Path | Body / Response |
| --- | --- | --- |
| GET | `/api/desktop/session` | `{session, updatedAt}`; `session` is `null` until the desktop saved one (or when a saved one cannot be read) |
| PUT | `/api/desktop/session` | `{version: 1, windows: [{key, appId, params?, rect: {x,y,w,h}\|null, state, minimized}], focused: key\|null, stage: {w,h}\|null}` -> `{updatedAt}`; replaces the session and publishes `desktop.session` |
| POST | `/api/desktop/session/changes` | `{base, changes}` -> `{updatedAt, session?}`: what changed on this page since version `base`, put into the session piece by piece, so that two pages that save at once keep both changes. `session` is the whole one when the page missed something. Publishes `desktop.session` |
| GET | `/api/prefs` | `{items: {name: value}}`: the account's own small choices, such as how File Station shows files |
| POST | `/api/prefs` | `{set: {name: value}, remove: [name]}`; at most 256 names of 128 characters, 64 KiB each, 512 KiB in all. Publishes `prefs.changed` |
| GET (WebSocket) | `/api/desktop/live` | the connection between the account's open pages; see below |

`changes` is `{windows?: [{key, appId?, place?: {rect, state, snap?, minimized},
params?, scroll?, fields?, dialogs?}], closed?: [key], order?: [key], focused?,
dialogs?}`: only the pieces that changed (`appId` with a new window, `value:
null` in `fields` for a text that is gone). The last writer of a piece wins.

`windows` are listed from the bottom of the stack to the top (at most 16).
`key` is the window's id in the session and `appId` the application (both 1–64
letters, digits, `-` or `_`, keys unique). `params` is where the app was, in the
shape the app accepts when it opens: `{path}` or `{section: "trash"}` (File
Station), `{tab}` (Control Panel), `{view?, package?}` or `{app}` (App Center),
`{view, container?}` (Docker). At most 4 KiB per window. `view` (optional)
is what is inside the window: `{scroll?: [{path, x, y, ratio, width}],
fields?: [{field, value}]}`. `path` and `field` name a scroll area and a text
field by where they are in the window (at most 512 bytes); `x`/`y` are pixels
for an area `width` pixels wide and `ratio` (`0..1`) how far down it is, used
on screens of another width. `fields` holds text typed into the window's text
fields and not saved yet; the desktop never includes password, one-time-code
or card fields, or the Terminal. At most 32 scroll
areas, 64 fields, 64 KiB per field and 192 KiB per window. `dialogs`
(optional, at most 4) are the dialogs open in the window: `[{name, params?,
view?}]`, where `name` is the app's name for the dialog (1–64 letters, digits,
`-` or `_`), `params` what it is about, in the shape the app opens it with
(at most 4 KiB, e.g. `{folder}` for File Station's New folder), and `view` the
text typed in it (as above). The app opens them again with that text.
The session's own `dialogs` (optional, same shape and limits) are dialogs of
the desktop itself, outside any window; today only `{"name": "sign-out"}`.
`rect` is the position and size when the window is neither maximized nor
snapped, in desktop pixels
(`null`: the default place). `state` is `normal|maximized|left|right|snapped`;
a `snapped` window has `snap: {x, y, w, h, group?}`: its place in a snap
layout as shares (`0..1`) of the desktop without the taskbar, and the snap
group (1–64 letters, digits, `-` or `_`) of the windows that share the screen
with it. `snap` is only allowed with `snapped` (`left`/`right` from older
sessions are halves without a group). Unknown
fields, invalid values and a `focused` key that is not in `windows` are `400`.

### The live desktop (`/api/desktop/live`)

A page connects when it hears that another page of the account is open
(`pages` in the event stream's `hello`, or a `desktop.pages` event with `{open}`)
while somebody looks at it, and leaves when it has been alone or hidden for 25
seconds. It takes the same origin as RAST and the CSRF token in the first
message, and ends with the session. At most 24 pages are connected per account;
a message has at most 8 MiB, and a page says at most 400 a second. Messages are
JSON objects named by `t`:

| The page says | What happens |
| --- | --- |
| `start {csrf, page, version, name, device, color, visible}` | the first message; the page gets `hello {you, people, v, held, session?}` (`session` when its `version` is not the newest). Each of `people` is `{p, page, name, device, color, visible, focus, follow}` |
| `at {at}`, `off` | the others hear where it points: `at` is `{i: [x, y, w, h], w?, e?, o?, d?, touch?}`, a place in the window `w` (or the desktop) and in the element `e` under the pointer |
| `grab {w}`, `move {w, r\|s}`, `drop {w}` | a window on its way; `held {w, p}` answers when somebody else has it |
| `set {id, changes}` | changes of the session, as above; `ok {id, b, v}` or `no {id, error, v, session}` answers, and the others hear `set {p, b, v, changes}` |
| `text {k, n, b, edits, start?, of?, has?, file?}` | somebody typed in the text `k` (`<window>/<field>`): each of `edits`, `{at, del?, ins?}`, one after the other, puts `ins` in the place of `del` UTF-16 units at `at`. They were made for version `b`, or (`null`) for `start`, a change of the file as of `of`, which nobody shares yet. `typed {k, n, v, has?}` answers, or `whole {k, n, v, text, of, saved, has}` when the page has to put its words into that first; the others hear `text {p, page, n, k, v, edits, start?, of?, has?}` |
| `whole {k, n}` | `whole {k, n, v, text, of, saved, has}` answers (`v` is `null` without such a text; `saved`: it is the file as of `of`) |
| `end {k, v?, of}` | the text was saved as it was at `v`, as the file of the time `of`; the others hear `saved {k, of}` if that is new. Without `v` it goes on under another name |
| `forget {k}` | the changes of the text are given up: all pages, this one too, hear `forget {p, k}` |
| `in {k}` | the field it types in (`<window>/page`: that window's page, which is a frame) |
| `me {name?, visible?, focus?, follow?}` | the others hear `who {who}` |
| `say {text}` | a few words beside its pointer (at most 280 letters) |
| `all` | `all {v, session}` answers |

`gone {p}` says that a page left, and `bye {why}` that the server ends the
connection. The server says `hi` every 25 seconds, and the page answers `hi`.
Pointers and windows on their way are passed on and never kept; texts are kept
in memory while a page is connected.

`n` numbers a page's questions about texts, and the answer has it too. `has`
says whose words are in a text: `[[page, n], …]`, with the number of each page's
last ones. By it a page that was away knows which of its words arrived, and what
a text lacks that began again without it; it puts both together then, so that
every word is there once. `p-file` stands there for words that came with a file,
with the file's time as the number, and `file` says that a text has all of such
a file. A text that is a change of a newer file takes the place of one of an
older file; pages that have words in that one bring them along.

## Users, groups and access policy (admin)

NAS-style groups with per-group shared-folder and application rules. Precedence:
explicit **No Access** (user or any group) wins; otherwise the strongest grant
wins (`write` includes `read`); when no rule grants anything the legacy
`share_members` ACL decides (there is no implicit owner grant), so upgraded
installations keep their v0.1.x access. Personal homes keep ownership rules; administrators bypass
folder policy, and group permissions never grant administrator capabilities.

Folder rules: `inherit | none | read | write`. Application rules:
`inherit | none | allow` for the ids of `GET /api/access/apps` (group `allow` for Docker/Backup is read-only
status metadata: no env values, logs, archive downloads or restore guide;
deploy/config/mutations remain admin-only; for App Center it lets the
group manage packages, except approving a new GitHub source). Folder rules reference shared
folders by stable id (`shareId`); `shareName` is accepted on input and always
returned with the current name.

| Method | Path | Notes |
| --- | --- | --- |
| GET | `/api/groups?page=&perPage=&q=` | `{items:[{id,name,description,memberCount,folderRuleCount,appRuleCount,createdAt,updatedAt}],page,perPage,total}` |
| POST | `/api/groups` | `{name, description?, members:[userId], folderRules:[{shareId?,shareName?,rule}], appRules:[{appId,rule}]}` → GroupDetail |
| GET | `/api/groups/{id}` | GroupDetail with `members`, `folderRules`, `appRules` |
| PUT | `/api/groups/{id}` | same body; replaces the sets in one save; stable id across rename |
| DELETE | `/api/groups/{id}` | `{deleted,groupId,affectedUsers,affectedFolderRules,affectedAppRules,retained}`; users/folders/files are kept |
| GET | `/api/groups/{id}/members?q=&page=&perPage=` | searchable member page incl. deactivated accounts: `{items:[{userId,username,displayName,role,active}],page,perPage,total,inactiveTotal}` |
| GET | `/api/groups/{id}/impact` | deletion preview per member: `{members,folderRules,appRules,users:[{userId,username,displayName,active,changes:[{kind,resourceId,resource,before,after}]}],evaluated,truncated,retained}` |
| GET | `/api/users?q=&active=all\|active\|inactive` | items additionally expose `groups:[{id,name}]` and `groupIds` |
| GET | `/api/users/{id}/groups` | `{groupIds, groups:[{id,name}]}` |
| PUT | `/api/users/{id}/groups` | `{groupIds}` (atomic replace) |
| GET | `/api/users/{id}/access-rules` | direct user overrides: `{folderRules,appRules}` |
| PUT | `/api/users/{id}/access-rules` | replace direct overrides (explicit deny/grant) |
| GET | `/api/users/{id}/effective-access?q=&level=&page=&perPage=` | evaluator explanation: `{user,groups,folders:[{shareId,shareName,path,level,sources,fallback,conflict?}],foldersTotal,foldersAll,page,perPage,levelCounts,apps:[...]}`; `fallback` is `admin`, `explicit`, `legacy-acl` or `none` |
| GET | `/api/access/me` | caller's own effective access, same query (hidden shares omitted) |
| GET | `/api/access/apps` | every app a rule can name: `{items:[{appId,label,description,appCenter,installed,defaultAllowed,alwaysAllowed,adminOnly,allowReadOnly}]}`. Installed App Center apps included, and apps that are gone but still have a rule (`installed:false`) |

`GET /api/auth/me` includes `permissions: {apps: {<id>:{allowed,readOnly,label,installed}},
groups:[{id,name}]}` used by the launcher. Live updates: `group.changed`
(admin, `{reason,groupId}`) and `access.changed` (user-scoped,
`{reason,groupId?,userId,changedBy}`); SSE events are additionally filtered by
the account's current application access. Audit actions: `group.create`,
`group.update`, `group.members_update`, `group.permissions_update`,
`group.delete`, `user.groups_update`, `user.access_update`.

## Realtime events and live logs

`GET /api/events` is an authenticated SSE stream scoped server-side:

* `hello` first frame: `{seq, ts, userId, admin, sessionId, version}`,
* filtered domain events (see `docs/REALTIME.md` for the catalogue and
  authorization scopes; clients only receive events they may see),
* `ping` every 15 s (staleness detection),
* `resync` if the server-side broadcast buffer lagged; clients then fetch a
  fresh authorized snapshot,
* `session.revoked` followed by the stream closing when the session expires,
  is revoked, the account is disabled or its role changes.

The SSE `id` is a process-wide monotonic sequence number; clients drop
duplicates, detect gaps and reconcile. Credentials stay in the cookie; tokens
never appear in the event URL.

| Method | Path | Notes |
| --- | --- | --- |
| GET | `/api/events` | authenticated event stream (admin and user scope filtering) |
| GET | `/api/apps/{id}/logs/stream?tail=200` | admin-only SSE log stream; bounded ring buffer, `app.logs` events with `{appId, lines:[{ts,stream,message}], reset?}`; the session and active-admin status are revalidated before every poll |

Event kinds include `monitor`, `file.changed`, `file.quota`, `files.resync`,
`job.*`, `app.changed`, `app.logs`, `docker.changed`, `backup.changed`,
`audit.created`, `user.changed`, `settings.changed`, `appearance.changed`,
`package.changed`, `package.catalog`, `hardware.changed`, `hardware.leases`,
`hardware.grants`, `hardware.sessions`, `terminal.changed`, `ai.delta`, `ai.message`,
`ai.conversation`, `ai.config`.

## Conventions for implementers

* Authorisation is checked **server-side** on every object. Hiding UI is never
  a control.
* Filesystem handlers must resolve paths inside the allowed roots only, reject
  `..`, and open with `O_NOFOLLOW` semantics where applicable.
* Any long operation returns a `jobId`; the UI follows `job.*` SSE events.
* Audit every mutation with `audit::record`.
