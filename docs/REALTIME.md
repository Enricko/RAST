# Realtime synchronization contract (internal)

RAST keeps every open window up to date with one authenticated SSE connection
per browser tab. This document is the contract between the Rust backend, the
shared frontend realtime layer and the individual applications.

## Backend

### Event envelope

`src/events.rs` publishes scoped, globally ordered events:

| Field | Meaning |
| --- | --- |
| `seq` | Process-wide monotonic sequence (SSE `id`), assigned and sent under one lock so subscribers always see ascending ids. Ids skip events the account may not see and restart at 1 with a new process, so they are a per-connection cursor, not a gap detector (see *Sequencing* below). |
| `kind` | Event name (table below). |
| `ts` | Epoch milliseconds. |
| `scope` | `Broadcast`, `Admin`, `User(id)`, `Users(ids)`, `UserAndAdmin(id)`, `Share(shareId)`. Never serialised. |
| `data` | JSON payload. |

Helpers on `AppState.events`:

```rust
publish(kind, data)                       // everyone
publish_user(kind, user_id, data)         // one account
publish_user_and_admin(kind, user_id, data)
publish_users(kind, user_ids, data)       // explicit audience (e.g. share members)
publish_admin(kind, data)                 // administrators
publish_share(kind, share_id, data)       // whoever may read that shared folder now
```

`Share(shareId)` is decided **per delivery** by the folder evaluator
(`access::folder_access_by_id`, cached and generation-aware): administrators
(who may open every shared folder), legacy members, direct and group grants,
minus explicit denials. A grant or revocation applies to the very next event
on an already-open stream, and no audience list is ever put in a payload.

Events are additionally filtered by the account's current **application access**
(group policy): a user who cannot use File Station, Applications, Backup Center or
Activity Logs receives none of that app's events, and `access.changed` is always
delivered so clients can reauthorize.

`GET /api/events` (protected) sends `hello` (seq, identity, `sessionId`, and
`pages`: how many of the account's desktops are open),
then filtered events, `ping` heartbeats every 15 s and `resync` when the
broadcast receiver lagged or a gap was detected (the event that revealed the
gap is still delivered after the `resync`). Sessions are revalidated every
20 s; revoked, expired, disabled or role-changed sessions receive
`session.revoked` and the stream closes. Events are published **after** the
underlying database/filesystem change committed. When the server shuts down
(SIGTERM/restart) every event and log stream ends immediately, so a restart
is not held open by connected browsers; clients reconnect and resynchronise.

### Sequencing

* `hello` reports the stream's starting cursor (read *before* subscribing, so
  an event published in between surfaces as a gap instead of being skipped).
* Clients treat every `hello` as a **new cursor**: after a restart ids begin
  at 1 again, and a cursor kept from the previous process would discard every
  new event (this was the cause of missed shared-folder updates).
* Within one connection, frames older than the cursor are dropped. An id jump
  is normal (events for other accounts are skipped) and is **not** a gap;
  missed events are signalled only by the server's `resync` frame and by the
  reconnect itself, both of which trigger an authorized snapshot refresh.

### Event catalogue

| Kind | Scope | Data |
| --- | --- | --- |
| `monitor` | Broadcast | host/container snapshot with `gpus`, redacted per account by the stream (Resource Monitor and the desktop widgets share it); GPU labels, PCI addresses, `needs` and `message` follow the role |
| `job.queued/start/progress/done/failed/cancelled` | UserAndAdmin(owner) | `{id, kind, progress, total, message, userId, result?, error?}` |
| `file.changed` | `User(owner)` for homes; `Share(shareId)` for shared folders; recycle-bin purges `User(actor)` | `{op, path, paths:[parent dirs to refetch], userId (actor, `null` for external), shareId? , entry? (without the actor's `readable`/`writable`), source:"api"|"external"}` — copy/move/delete jobs publish the source and destination entries that changed, also when the job fails or is cancelled part-way |
| `desktop.session` | User | `{session, updatedAt, origin}` after the account's windows changed on one of its pages |
| `prefs.changed` | User | `{set, remove, origin}`: small choices of the account that one of its pages changed (`GET /api/prefs`) |
| `desktop.pages` | User | `{open}` when several of the account's desktops are open and some are not connected with each other yet (see *The live desktop*) |
| `visits.changed` | User | `{}` when somebody who visits the account's desktop comes or goes (`GET /api/visits`) |
| `file.quota` | owner | `{usedBytes, quotaBytes, trashBytes, userId}` |
| `file.marks` | owner | `{what:"tags"\|"recents"}`: color tags or recently opened files changed; they also go along with `rename`, `move`, `delete` and `restore` |
| `file.dragged` | owner | `{id}` when the browser asks for a file or zip dragged out of a page, which named the drag in the address (`&drag=<id>`) |
| `files.resync` | Broadcast | `{reason}` when a watcher overflowed |
| `links.changed` | UserAndAdmin(owner), app `files`; Broadcast for `rules` | `{reason:"created"\|"changed"\|"stopped"\|"used"}` when a share link is made, changed, stopped or downloaded; `{reason:"rules"}` after an administrator changes who may share (File Station updates its marks and share dialogs, Control Panel → Share links its list) |
| `app.changed` | Admin | `{appId, status, containers}` |
| `app.logs` | Admin | `{appId, lines:[{ts,stream,message}]}` (bounded stream) |
| `docker.changed` | Admin | `{available, version, reason}` |
| `alerts.changed` | Admin | `{part:"alerts"}` (Control Panel → Alerts reads the rules, what is firing and the last deliveries again) |
| `overload.changed` | Admin | `{part:"overload"}` (Control Panel → Overload protection reads what is limited, what happened lately and the choices again) |
| `docker.inventory` | Admin | `{kind: "containers"\|"images"\|"volumes", source?: "docker"}` after a container, image or volume change made in RAST, and (`source: "docker"`) the moment Docker reports one made outside it: the worker's `events` stream passes on `docker events` as type + action only (`src/worker/events.rs`, `src/docker/watch.rs`; changes within 400 ms are announced once). Applications reloads its lists and an open container page |
| `studio.changed` | UserAndAdmin(owner), app `studio` | `{projectId, reason:"created"\|"updated"\|"deleted"\|"deploying"\|"building"\|"deployed"\|"failed"\|"started"\|"stopped"\|"undeployed"\|"packaged"\|"domains"}` (Web Apps reloads its apps; `deployed` and `started` reload the preview). `{reason:"domains"}` without a `projectId` goes to administrators when the way in for every app, the base domain or the tunnel on this server changed. Logs are read every 2 s, and an app's `.env` files every 10 s, while their tab is open |
| `terminal.changed` | User(owner), app `terminal` | `{reason:"opened"\|"closed"\|"exited"}` (Terminal lists the account's shells again: shells opened elsewhere show as tabs, shells closed elsewhere end) |
| `app.server` | Admin | `{app, server}` when an app package's server program changes state (`server` as in `GET /api/appfiles`: `{state, pid, restarts, lastError, since, needs?}`; `needs` is `helper` or `helper-restart` while the root helper is off or old). App Center updates the app's page and notice in place |
| `app.guests` | Broadcast | `{app}` when an administrator allowed or closed an app's page for people without an account (`app.guests` in its manifest); its windows fetch `GET /api/appguests/{app}` again, and open pages of guests are looked at again |
| `app.site` | Broadcast | `{app}` when an administrator chose a web address of an app package (`app.site` in its manifest); its windows fetch `GET /api/appsites/{app}` again, and desktops `GET /api/appfiles` (a web browser gets links once its addresses are chosen) |
| `backup.changed` | Admin | `{reason, id?}` |
| `hardware.changed` | Admin | `{scanning}` when a hardware scan starts (`true`) and when it ends (`false`); pages fetch `GET /api/hardware` again |
| `hardware.leases` | Admin, app `controlpanel` | `{revision, used}` when a lease starts or ends or slots change, at most one per second; Control Panel → Hardware fetches `GET /api/hardware/leases` again |
| `hardware.grants` | Admin, app `controlpanel` | `{appId}` when an app's device grant changes or a package with grants is uninstalled; pages fetch `GET /api/hardware/grants` again |
| `system.update` | Admin | `{}` after an update check, an install starting or finishing (Control Panel → Update reloads `GET /api/system/update`) |
| `mail.changed` | Users holding the address (its account; a shared address's accounts and group members) and administrators, app `mail`; Broadcast for settings every Mail window shows | `{addressId}` after mail arrives, is sent, read, moved or deleted, or the address changes; `{reason:"settings"}` after the domain, sending or the Worker secret changes (Mail reloads its lists, Control Panel → Mail its counts) |
| `security.changed` | Admin, app `controlpanel` | `{part:"firewall"}` when the firewall, fail2ban, a jail's bans or the open ports change (seen by the 5-minute watcher or any page's look) and after an unban; `{part:"certificates", checking?}` when a check starts or ends and when the list or the warning threshold changes; `{part:"policy", keys}` after the security settings change; `{part:"protection"}` when Auto Block blocks an address or a list changes; `{part:"firewall"\|"policy", component, installing:jobId}` when an install of fail2ban / ufw (firewall) or CPU microcode (policy) starts and `{…, component, installed}` when it ends; `{part:"firewall"}` after fail2ban settings, its service or a ban change (Control Panel → Security reloads the open tab; its pages also look again every 15 seconds while open) |
| `security.idle` | Broadcast | `{idleLogoutMinutes}` after the logout timer changes (every desktop restarts its idle count with the new limit) |
| `mail.admin` | Admin | `{}` after an administrator changes a Mail setting, and when the queue, a mailbox fetched elsewhere, the mail server or the last message a way brought in changes (Control Panel → Mail reloads `GET /api/mail/admin` and redraws open dialogs' status) |
| `package.changed` | Accounts allowed to open App Center (admins, group `allow`) | `{packageId, version?, reason:"queued"\|"started"\|"installed"\|"failed"\|"default"\|"removed"\|"consumers", jobId?, error?}` |
| `package.catalog` | Accounts allowed to open App Center | `{reason:"checking"}`, then `{reason:"checked", changed, sequence, error}` after every manual or automatic check |
| `ai.delta` | User(owner), app `agent` | `{conversationId, messageId, seq, text, reasoning}`: text a running reply added to its current step (after its last tool block) since the previous delta (`seq` from 1 per run; a gap means: load the chat again) |
| `ai.message` | UserAndAdmin(owner), app `agent` | `{conversationId, message, running, seq?}` for each stored message, when a reply's tool calls change (`seq`: deltas already in it), and when a reply ends or waits for a tool answer |
| `ai.conversation` | UserAndAdmin(owner), app `agent` | `{conversation, deleted?}` |
| `ai.config` | Broadcast, app `agent` | `{what:"providers"\|"agents"\|"skills"\|"limits"\|"search"}` after an administrator changes the setup |
| `audit.created` | UserAndAdmin(actor) / Admin | audit row (already emitted by `audit::record`) |
| `user.changed` | Admin (and the account for its own edits and password) | `{userId, event:"created"|"updated"|"deactivated"|"signed_in"|"locked"|"password"}`; the last three are no edit of the account (an open access editor ignores them) |
| `session.changed` | UserAndAdmin(account) | `{userId}` after the account signs in or out, or a session of it is revoked or ends with a new password (Profile and the Users sessions dialog reload their lists) |
| `settings.changed` | Admin | `{keys:[...]}` |
| `group.changed` | Admin | `{reason, groupId}` (group list/editor refresh) |
| `access.changed` | User | `{reason, groupId?, userId, changedBy}` (launcher/File Station/apps reauthorize) |
| `appearance.changed` | User | `{reason, originSessionId, appearance?}` (a change that only moves widgets is applied silently in other tabs) |
| `session.revoked` | stream-local | `{reason}` (connection closes afterwards) |

The browser client (`core/sse.ts`) listens for every kind something
subscribes to, also kinds outside its built-in list (an EventSource hands a
named event only to a listener for that name).

Rules:

* Only publish what changed; include the affected identifiers so clients can
  decide whether they care.
* Never include secrets, session tokens, file contents or other users' data in
  an event. Scoping is enforced server-side.
* Long operations publish job progress; the domain event is emitted once, on
  commit.

### External changes

* **Files:** a watcher (`notify`) covers folders in `storage_dir/homes` and
  `storage_dir/shared` only, debounced ~400 ms, bounded to a few thousand
  events/second with coalescing. Overflow emits `files.resync`. Paths are mapped
  to the owning account (homes) or the shared folder's id (shared) before
  publishing; readers of the folder are decided per delivery.
  On Linux it watches the folders someone looks at: listing a folder, asking for
  a file or its text, search results and an open desktop (`/Desktop`) start it,
  before the folder is read, and the last 4,096 stay watched. So an app hears of
  changes in every folder it asked `/api/files` for, and asks again after a
  reconnect. Watching both trees whole (as on macOS, where it costs nothing)
  would read through every folder at each start: minutes on a hard disk.
* **Containers:** RAST follows Docker's own event stream; a reconciler compares
  managed application state after each change and emits `app.changed` when it
  differs. It also looks by itself: once a minute while the stream is open,
  every 5 s while there is none (Docker or the worker stopped).
* **Logs:** `GET /api/apps/{id}/logs/stream` is an admin SSE stream with a
  bounded ring buffer (last ~500 lines) and rotation-safe incremental reads.

## Frontend

`core/sse.ts` owns the single `EventSource` per tab:

* named SSE events reach the page only for kinds listed in `KNOWN_EVENTS`;
  `tests/event_kinds.rs` fails when the server publishes a kind that is missing
  there (App Center's events were once silently dropped this way),

* sequencing (per-connection cursor reset by `hello`, older frames dropped,
  `resync` from the server), `hello`/`ping`/`resync`,
* exponential backoff with jitter (1 s → 30 s), stale detection after 45 s,
  `online`/`offline` and visibility/wake handling,
* `onResync` for views that must refetch snapshots,
* `ConnectionState = connected | connecting | reconnecting | offline`.

`core/realtime.ts` is the shared store:

```ts
const realtime = getRealtime(ctx.events);      // one per tab
const off = realtime.on<T>(kind, (data) => …); // auto-unsubscribed on dispose
const offResync = realtime.onResync(() => refreshSnapshot());
const debounced = debounceTask(() => reload(), 250);
realtime.cache.load(key, fetcher, { maxAgeMs }); // dedupe + share
```

Application rules:

1. Subscribe to the kinds that affect you and refetch only the affected,
   authorized data (debounced for bursts). Keep selection, scroll offset,
   filters and expanded state across the refresh; never remount the desktop.
2. Apply the server response of the user's own action first; reconcile with the
   event that follows (de-duplicate, do not regress newer data).
3. On `resync`/reconnect, fetch a fresh snapshot of the active view.
4. Remove routine “Refresh” buttons once realtime works; keep contextual
   Retry/Reconnect for failures.
5. Unsubscribe on window close (`ctx.onDispose`) and when the shell stops the
   stream at sign-out.

## The live desktop

The event stream tells a page what changed. People who work on one desktop at
the same time need more: pointers, windows on their way and text while it is
typed. Pages of one account that are open together are connected with each
other for that by a WebSocket, `GET /api/desktop/live` ([API.md](API.md) has
its messages); a page alone has none. `src/together/` is the server's side,
`frontend/src/shell/together/` the page's, which loads with the first other
page.

For an app this comes by itself, as long as it keeps to the rules above:

* **Fields** are shared as they are typed in, unless they are in an element
  with `data-sync="off"`. The app gets an `input` event for the others' words.
  A field the app empties itself after its person did something there, as a
  chat does once the words are sent, is empty for all. What else an app writes
  into a field by itself, it writes on every page.
* **Where the app is** (`ctx.saveState`, `ctx.onPlace`) is the same everywhere:
  save what somebody chose, not what the app did by itself.
* **What somebody sets without typing** (a box, an entry of a list, a date, a
  tab of a `tablist`, a choice of a `radiogroup`, a `details`, a button with
  `aria-expanded`) is set on the others too, as a person would, so the app gets
  its events. Left out is what sends a changing request at once or opens a
  dialog: the others hear of what it did. A form's boxes are kept with the window
  until the app saves something. `data-looks="own"` or `data-sync="off"` around
  a part keeps it to its page.
* **Another way to show something** (an icon size, opened folders, a selection)
  is a look: `const chose = ctx.look(name, { read, show })`. `read()` says what
  it is now, as JSON; `show(value)` shows what another page has, or what the
  window had before a reload; call `chose()` when the person chose something.
  A choice for the whole account, such as the size of the letters, goes in
  `accountPrefs` (`core/prefs.ts`, event `prefs.changed`) instead of
  `localStorage`.
  A button that stays pressed (`aria-pressed`) and one that opens a panel over
  the window (`aria-haspopup="dialog"`, and `aria-expanded` while it is open)
  count as well. A panel closed by a click beside it on another page stays
  open where it was opened. What is called "Show values", "Reveal the password"
  or the like stays on its screen.
* **Dialogs** follow by themselves: the click that opened one is done again on
  the other pages, and they close together (`shell/window-clicks.ts`). That
  covers a dialog that opens within 1.5 s of a click, when that click sends no
  changing request until 250 ms after. The other page finds the control by its
  name and its row, waits until nobody works in that window, and the window's
  app can send no change until its dialog is open and 0.6 s after (`shell/window-hold.ts`: `ctx.api`, and
  `fetch` below the package's `apiPrefix`); a dialog that asks about something
  else there closes at once. For any other dialog, or to have it back in a list
  that changed, name it: `sharedDialog()` (`core/shared-dialog.ts`), or
  `ctx.dialog` and `ctx.onDialog`.
* **A text the app keeps itself**, such as a document, is shared with
  `ctx.shareText(name, field, source)`. `saving()` goes before a save, and what
  it returns after it; `settled()` makes it a save for all; `fresh()` goes with
  a text that was read anew; and `core/undo.ts` takes back one's own words among
  those of others. `source.before()` says what the file was earlier, so that a
  device which comes back with words for that file finds its place.
* **A file that several pages may save** goes with the version it began from:
  `api.upload(folder, file, { overwrite: true, was })`, where `was` is the
  `modifiedAt` of what the page read or saved last. The server refuses it with
  `changed` when somebody was faster, and the app keeps both. WordCraft and
  PdfCraft work so (`core/web-window.ts`): their pages draw a document
  themselves, so the others see it saved rather than typed.
* **A page in a frame**, which the desktop does not see into, tells it with
  `ctx.writing(on)` that somebody writes in it: the others see a frame in that
  person's color around it.
* **`ctx.elsewhere`** is true in a window that somebody opened on another page
  just now: what the app starts by itself (a shell, a new document) starts
  there. `ctx.onLive` says whether others are here at all.
* **Focus**: an app may focus its field when it opens. While others are here,
  windows behind the one in front are `inert`, so that it takes nobody's keys.

## Verification hooks

`docs/REALTIME.md` is covered by tests: event scoping (`src/events.rs`),
SSE authorization/lifecycle, filesystem watcher mapping and API event emission.
The live desktop is covered from both ends: `src/together/` and
`frontend/tests/together-*.test.ts` follow the same vectors
(`tests/fixtures/together-*.json`), and simulated pages on slow lines type, save,
come and go in random order until all must show the same.
