# Package users (internal)

Every app package's server program runs under a system user of its own,
in a systemd unit of its own that RAST's root helper starts. This document
is the plan: the problem, the decisions, the design, the tasks, and the
rollout. Update it when a decision changes.

Status: built, 2026-12-06, branch `fix/package-users` (stacked on
`feat/hardware-detection`, PR #12). Tasks 1-13 are done (§8); task 14, the
rollout (§9), waits for the maintainer's OK for the helper restart. Where the
code differs from this plan, the code wins; §12 lists the differences.

## 1. Why

Package servers ran under RAST's own user, as children of `rast serve`
inside `rast.service` (`supervise` in `src/apphost/mod.rs`). Each package
now gets a user of its own: it sees only its own folders and reaches RAST
only through its two sockets and the host API. Packages come signed from
the catalog; a user per package keeps each one inside its own space.

Prod today (2026-12-05):

| App id | Package | Server | Process user | Folder owner |
| --- | --- | --- | --- | --- |
| `agent` | `ai-agent` 1.20.0 | `bin/rast-ai-agent` | `rast` | `rast:rast 0700`, `app.sock` 0600 |
| `rastweb` | `rast-web` 0.1.0-preview.6 | `bin/rast-web` | `rast` | `rast:rast 0700`, `app.sock` 0750 |
| `code` | `code-editor` | none (window only) | — | `rast:rast 0700` |
| `pdfcraft`, `wordcraft` | Craft web apps | none (window only) | — | `rast:rast 0700` |

Every app, window-only too, gets a `host.sock` today.

## 2. Decisions

| Question | Decision |
| --- | --- |
| Who starts package servers | The root helper, through a new `app` request: one transient unit per app, `rast-app-<id>.service`, from a fixed template. RAST cannot switch uids (`NoNewPrivileges`, empty `CapabilityBoundingSet`), so root or systemd has to. The helper already starts transient units from fixed templates (hardware probe, §15.5 of `BROWSER-DESIGN.md`). A systemd template unit (`rast-app@.service`) would need a file in `/etc/systemd/system` and per-version properties RAST cannot pass. |
| Which user | Static system users the helper creates: `rast-app-<id>`, uid from the system range, own primary group, no other groups, home = the data folder, shell `nologin`, password locked. `DynamicUser` is rejected (§4.2). |
| Data | Stays at `<data_dir>/apps/<id>/data`, owned by the package user, 0700. The helper moves ownership on the first start (idempotent). |
| Sockets | Two folders per app: `app/` (package listens, RAST connects) and `host/` (RAST listens, package connects). setgid folders give the socket the other side's group. Both sides check the peer's uid after connecting. |
| Secrets | `RAST_APP_TOKEN` and the OAuth client variables go into a root-owned `EnvironmentFile`, never into unit properties. The token is also a credential (`LoadCredential`). The env var stays for compatibility. |
| Restarts | systemd restarts the server (`Restart=always`, 1 s doubling to 60 s). RAST reads the state from the helper. |
| RAST restarts | Package units have `BindsTo=rast.service`: they stop with RAST, as today. RAST starts them again with a new token. Fixed unit names rule out duplicates. |
| Logs | The unit's own journal: `journalctl -u rast-app-<id>`. App Center shows the last lines on failure. |
| Without the helper | Package servers stay stopped, with a notice. An explicit setting, `app_servers_same_user = true`, keeps today's same-uid mode for development, with a loud warning. `scripts/run-local.sh` sets it. |
| Helper peers | Also check the peer's cgroup: only processes in `rast.service` (and root). |
| Host API | Command and session routes (`/v1/terminal/*`, `/v1/sandbox/*`, `/v1/users/{id}/window-sessions`) only for granted apps (RAST AI), hard-coded in RAST. `/v1/sandbox/*` keeps its per-account sandbox check. Other apps get 403 `not_granted` (§10). An administrator rule for `/v1/terminal/*` waits (§11). |
| Schema | No `rast.db` or `agent.db` change. No host API version bump: 12 stays reserved for RAST Browser phase 3. |

## 3. What packages need today

Two catalog packages have a server program. Window-only packages (`code`,
Craft apps) get no unit and no user.

| | RAST AI (`ai-agent`, app `agent`) | RAST Web (`rast-web`, app `rastweb`) |
| --- | --- | --- |
| Network | Out to model providers (some may sit on the LAN or `127.0.0.1`), GitHub, price lists. Listens on `127.0.0.1:<random>` for Chrome's public-only proxy. Connects to RAST's `localUrl`. | Out to public sites (own public-only resolver). |
| Own child processes | None. | None. |
| Units through the helper | Chrome per chat (as `nobody`, `IPAddressAllow=127.0.0.1`), LibreOffice conversions (as `nobody`, no network), guest read-only commands, administrators' root commands: all via host API `/v1/terminal/run` → `systemd-run`. | None. |
| Sockets | `app.sock` (chmod 0600 after bind). Chrome's DevTools socket `data/browser/<id>.sock` 0600: systemd (root) connects it as the unit's stdin/stdout. | `app.sock` (mode from the umask). |
| Files | `data/`: `agent.db` (+ WAL, 49 MB), `secret.key`, `ai-files/<user>/`, `browser/`, `convert/` (input and pre-created output files that systemd opens as root), `converted/`. Uploads up to 500 MiB go to the person's RAST files through File Station; RAST AI reads them over the host API. GitHub tokens are in `agent.db`, encrypted with its `secret.key`. | `data/accounts/<id>/` (cookies, site storage, sites). Downloads up to 64 MiB in memory, then to RAST files. |
| Host API | Nearly all routes: info, users, groups, apps, window sessions, desktop requests and windows, events, audit, notifications, terminal and sandbox runs (kept runs, `env`), files (list, read, search, write, mkdir, bytes), webstorage, migrate (done long ago). | `files/list`, `files/mkdir`, `PUT files/bytes`, `audit`. |
| GPU | None. | None. |
| Memory now | 66 MB RSS, 14 threads | 7 MB RSS, 13 threads |

RAST itself never reads package data in normal work. The backup's `db`,
`config`, `users` and `apps` scopes do not read it (`apps` means Docker
app definitions). The `system` scope tars the server as root through the
helper, with `--numeric-owner`, so ownership does not matter there.
Uninstalling a package keeps its data folder.

## 4. Design

### 4.1 Overview

```
rast.service (uid rast)                    rast-terminal.service (root)
  supervise(app)                              app op
   1 ── {"do":"prepare","app":"agent"} ────►  user rast-app-agent, folders, chown once
   2    bind host/host.sock (0660, group pkg)
   3 ── {"do":"start", …token…} ───────────►  /run/rast-apps/agent/{env,token} (root 0400)
                                              systemd-run --unit=rast-app-agent … (fixed template)
   4    every 5 s {"do":"status"} ─────────►  systemctl show 'rast-app-*.service'
   5    proxy: connect app/app.sock,
        SO_PEERCRED uid == rast-app-agent
                                           rast-app-agent.service (uid rast-app-agent)
                                              sees /var/lib/rast as an empty tmpfs plus:
                                              version folder (ro), data/ (rw), app/ (rw), host/ (ro)
```

### 4.2 Users

- Name: `rast-app-<id>` when it fits 31 characters (ids up to 22
  characters). Longer ids: `rast-app-<first 15 of id>-<first 6 hex of
  SHA-256(id)>`, 31 characters. systemd refuses longer user names.
- Created with a fixed argv: `/usr/sbin/useradd --system --user-group
  --no-create-home --home-dir <data_dir>/apps/<id>/data --shell
  /usr/sbin/nologin --comment "RAST app <id>" <name>`.
- An existing user is adopted only when its comment is `RAST app <id>`,
  its shell is `nologin`, its primary group has its name, and its uid is
  below 1000, not 0 and not RAST's. Otherwise the helper refuses
  (`user_taken`).
- Never in the `rast` group: that group opens the helper socket and RAST's
  0640 files. RAST is never in a package group.
- Uninstall keeps the user and the data, as today (data stays). Removing
  both is a later, separate action that asks first.

Why not `DynamicUser=yes`:

| Concern | Static user | `DynamicUser` |
| --- | --- | --- |
| Data path | Same as today | Must move to `/var/lib/private/<name>` (`StateDirectory`); `RAST_APP_DATA` changes |
| Stable owner across restarts and upgrades | Yes | uid hashed from the name; may change, then systemd re-chowns the whole tree |
| Backups | `--numeric-owner` tar restores the same uid on this server | Restored files carry a uid nobody owns until the unit runs |
| `sudo -u` workflows (agent.db dumps) | `sudo -u rast-app-agent sqlite3 …` | No passwd entry while the unit is stopped |
| `ls -l` | Readable names | Bare numbers while stopped |
| System files | Writes `/etc/passwd`, `/etc/group`, `/etc/shadow` through `useradd` | None |

The maintainer must OK that the helper adds system users (§11).

### 4.3 Folders and sockets

| Path | Owner | Mode | Who uses it |
| --- | --- | --- | --- |
| `<data_dir>/apps/` | `rast:rast` | 0751 (was 0750) | traverse only, for `sudo -u rast-app-<id>` workflows |
| `<data_dir>/apps/<id>/` | `rast:rast` | 0711 (was 0700) | traverse only |
| `…/<id>/data/` | `rast-app-<id>:rast-app-<id>` | 0700 | the package (`RAST_APP_DATA`, `HOME`, working directory) |
| `…/<id>/app/` | `rast-app-<id>:rast` | 2750 | the package creates `app.sock`; setgid gives it group `rast`; RAST connects through the group |
| `…/<id>/app/app.sock` | `rast-app-<id>:rast` | 0660 or 0770 (unit `UMask=0007`) | RAST connects, then checks the peer uid |
| `…/<id>/host/` | `rast:rast-app-<id>` | 2750 | RAST creates `host.sock`; setgid gives it the package's group; the package cannot add or replace entries |
| `…/<id>/host/host.sock` | `rast:rast-app-<id>` | 0660 | the package connects; RAST checks the peer uid |
| `/run/rast-apps/` | `root:root` | 0700 | the helper's env and token files (outside the helper's `RuntimeDirectory`, so a helper restart keeps them for systemd's own restarts) |

- `RAST_APP_SOCKET` becomes `<id>/app/app.sock`, `RAST_HOST_SOCKET`
  `<id>/host/host.sock`. Both packages read the variables, so they follow.
  The longest path for a 40-character id is about 70 bytes, under
  `sun_path`'s 108.
- The unit binds whole folders, not socket files: RAST re-creating
  `host.sock` after its own restart shows up inside the unit.
- Inside the unit the paths are the same as outside:
  `TemporaryFileSystem=/var/lib/rast:ro` hides all of RAST's data, and the
  binds put back only the package's own folders and its version folder.
  `rast.db`, `secret.key`, `packages/`, `backups/`, other apps and Docker
  apps are not there.
- The traverse bits (0751, 0711) only matter on the host side. Every folder
  under them is 0700 or 2750 with no access for others.
- RAST no longer chmods `<id>/` or creates `data/` in own-user mode
  (`prepare_dir` today). The helper does.
- Window-only apps: no host socket, no user, no unit. Their old `data/`
  folders stay as they are.

**Migration** (the helper's `prepare`, idempotent, before the first start):

1. Create or adopt the user.
2. Folder modes as in the table. Create `app/` and `host/`.
3. Remove the old top-level `app.sock` and `host.sock` (sockets only,
   checked with `lstat`; the old process has stopped with RAST).
4. When `data/` is not owned by the package user: walk it with
   descriptors (`openat2` with `RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS`,
   `fchownat(AT_SYMLINK_NOFOLLOW)`), on one filesystem. Change owner and
   group of directories, regular files with one link, sockets and FIFOs.
   Leave symlinks (their own owner via `lchown` is fine) and skip regular
   files with more than one link: such a file may be one of RAST's own,
   linked in while the package ran as `rast`. Skipped files are listed in
   the answer and logged. `data/` itself is changed last, so an interrupted
   walk runs again.
5. Modes inside `data/` are kept.

### 4.4 The helper request

One JSON line each way, like every helper op. `Request::App { action:
AppAction }` in `src/terminal/mod.rs`, both enums with
`deny_unknown_fields`.

```
→ {"op":"app","action":{"do":"prepare","app":"agent"}}
← {"ok":true,"user":"rast-app-agent","uid":996,"gid":996,"rastGid":980,
   "created":false,"migrated":true,"skipped":[],"dataDir":"/var/lib/rast"}

→ {"op":"app","action":{"do":"start","app":"agent","package":"ai-agent",
   "version":"1.20.0","executable":"bin/rast-ai-agent","rastVersion":"0.12.0",
   "hostApi":11,"token":"<64 hex>","rustLog":"info",
   "env":{"RAST_ANTIGRAVITY_CLIENT_ID":"…","RAST_ANTIGRAVITY_CLIENT_SECRET":"…"}}}
← {"ok":true,"unit":"rast-app-agent.service","pid":12345}

→ {"op":"app","action":{"do":"stop","app":"agent"}}
← {"ok":true,"was":"active"}

→ {"op":"app","action":{"do":"status"}}
← {"ok":true,"apps":[{"app":"agent","active":"active","sub":"running","pid":12345,
   "restarts":0,"since":1764950000000,"exit":null,"lines":["…"]}]}

→ {"op":"app","action":{"do":"open-socket","app":"agent"}}
← {"ok":true,"changed":true}
```

Checks (nothing from a request reaches an argv or a path unchecked):

| Field | Rule |
| --- | --- |
| `app` | the manifest's app id rule: 1-40 of `a-z`, `0-9`, `-`, not ending in `-` |
| `package` | the manifest's package id rule |
| `version` | parses as a package version; only `0-9A-Za-z.+-`; ≤ 64 |
| `executable` | `is_safe_relative_path`; only `A-Za-z0-9._/+-`; ≤ 255. The helper builds `<data_dir>/packages/runtimes/<package>/<version>/<executable>`, resolves it, and requires: inside the version folder, a regular executable file, owned by `rast` or root, not writable by group or others, and every folder up to `data_dir` likewise |
| `token` | exactly 64 lowercase hex |
| `env` | ≤ 16 names matching `RAST_<NAME>_CLIENT_ID` / `_CLIENT_SECRET` (the `passed_on` rule); values 1-1024 of `A-Za-z0-9._~+/=:-` (no quotes, `$`, backslash, spaces or newlines, so the env file cannot gain lines) |
| `rastVersion` | version rule; `hostApi` 1-999; `rustLog` ≤ 256 of `A-Za-z0-9_=,:.-` |

- Paths come from the helper's own config: it loads RAST's config
  (`RAST_CONFIG`, default `/etc/rast/rast.toml`) for `data_dir` and
  `storage_dir`. `prepare` answers its `dataDir`; RAST refuses own-user
  mode when it differs from its own ("restart rast-terminal.service after
  changing data_dir").
- The `rast` group's gid comes from `RAST_TERMINAL_PEER_USER`'s account,
  as for the socket.
- Versioning works like `files` and `hardware`: `status` gains
  `"apps": 1` (`APPS_VERSION`). `Launcher::app()` refuses by default
  (`unsupported`); only `HostLauncher` serves it, so the Docker worker's
  sandbox helper refuses.
- `start` stops a loaded unit of the same name first (`systemctl stop`,
  then `reset-failed`), removes a stale `app/app.sock`, writes
  `/run/rast-apps/<id>/env` and `token` (root 0400, folder 0700), then runs
  the unit. `stop` stops it and removes both files and the stale socket.
- `status` runs `systemctl show --property=Id,ActiveState,SubState,MainPID,NRestarts,ExecMainCode,ExecMainStatus,StateChangeTimestamp 'rast-app-*.service'`
  and, for units that are not running, `journalctl -u <unit> -n 3 -o cat
  --no-pager` (each line cleaned of control characters, ≤ 240 characters).
- `open-socket` is a compatibility step for package versions that chmod
  their socket 0600 (RAST AI up to 1.20.0). It opens
  `<data_dir>/apps/<id>/app/app.sock` with `O_PATH | O_NOFOLLOW`, requires
  a socket owned by the package user, and sets 0660 through
  `/proc/self/fd/<n>`. RAST asks once per socket, when a connect fails
  with `EACCES`.
- `rast terminal status` says "runs app servers as their own users", or
  "app servers after `sudo systemctl restart rast-terminal.service`".

### 4.5 The unit

`/usr/bin/systemd-run --quiet --unit=rast-app-<id> --description="RAST
app <id> (<package> <version>)" --service-type=exec
--expand-environment=no`, these properties, `--setenv` for the non-secret
variables, then `-- <executable>`. A golden-argv test pins it.

| Property | Value | Why |
| --- | --- | --- |
| `User`, `Group` | `rast-app-<id>` | the point of this plan |
| `BindsTo`, `After` | `rast.service` | stops with RAST, never outlives it (no orphans) |
| `Restart`, `RestartSec`, `RestartSteps`, `RestartMaxDelaySec` | `always`, `1s`, `6`, `60s` | today's 1, 2, 4 … 60 s (systemd ≥ 254; this server has 259) |
| `StartLimitIntervalSec` | `0` | the backoff limits restarts |
| `TimeoutStopSec`, `KillMode` | `10`, `control-group` | today's SIGTERM then SIGKILL after 10 s, children included |
| `WorkingDirectory` | the data folder | as today |
| `TemporaryFileSystem` | `<data_dir>:ro` | hides RAST's data |
| `BindReadOnlyPaths` | version folder; `host/` | the program; RAST's socket (connecting works on a read-only bind) |
| `BindPaths` | `data/`; `app/` | its data; its socket |
| `InaccessiblePaths` | `-/run/rast-terminal`, `-/run/rast`, `-/run/rast-apps`, `-/etc/rast`, `-<storage_dir>`, `-/run/docker.sock`, `-/var/run/docker.sock` | helper and worker sockets, settings, people's files, Docker |
| `ProtectSystem`, `ProtectHome`, `PrivateTmp`, `PrivateDevices` | `strict`, `yes`, `yes`, `yes` | read-only system; no homes; own `/tmp` (`TMPDIR=/tmp`); no devices |
| `NoNewPrivileges`, `CapabilityBoundingSet`, `AmbientCapabilities` | `yes`, empty, empty | no privileges |
| `RestrictSUIDSGID`, `RestrictNamespaces`, `RestrictRealtime`, `LockPersonality`, `MemoryDenyWriteExecute` | `yes` | neither server needs namespaces or JIT: Chrome and LibreOffice run in the helper's units |
| `ProtectKernelTunables`, `ProtectKernelModules`, `ProtectKernelLogs`, `ProtectControlGroups`, `ProtectClock`, `ProtectHostname` | `yes` | as `rast.service` |
| `ProtectProc` | `invisible` | other processes (RAST's environment) out of sight |
| `RestrictAddressFamilies` | `AF_UNIX AF_INET AF_INET6` | as `rast.service`, where both run today |
| `SystemCallArchitectures`, `SystemCallFilter`, `SystemCallErrorNumber` | `native`, `@system-service`, `EPERM` | both are tokio Rust programs; a test proves they start |
| `RemoveIPC`, `UMask`, `LimitCORE` | `yes`, `0007`, `0` | `0007` keeps a socket group-reachable (the group of `data/` files is the package's own) |
| `MemoryHigh`, `MemoryMax`, `TasksMax`, `CPUWeight` | `768M`, `1G`, `256`, `100` | own limits; `rast.service`'s 1 G no longer covers packages. Operators tune with a drop-in in `/etc/systemd/system/rast-app-<id>.service.d/` |
| `StandardOutput`, `StandardError`, `SyslogIdentifier`, `LogExtraFields` | `journal`, `journal`, `rast-app-<id>`, `RAST_APP=<id>` | §4.8 |
| `EnvironmentFile` | `/run/rast-apps/<id>/env` | secrets, §4.6 |
| `LoadCredential` | `rast-app-token:/run/rast-apps/<id>/token` | §4.6 |

Left out on purpose: `IPAddressDeny` (both need the internet; RAST AI may
use LAN or loopback model servers), `PrivateUsers` (breaks file owners),
`ProcSubset=pid` (would hide `/proc/meminfo` and friends from libraries
that read them; revisit with a test).

Non-secret variables (`--setenv`): `PATH=/usr/local/bin:/usr/bin:/bin`,
`HOME` and `RAST_APP_DATA` (the data folder), `LANG=C.UTF-8`,
`TMPDIR=/tmp`, `RAST_VERSION`, `RAST_HOST_API`, `RAST_APP_ID`,
`RAST_APP_VERSION`, `RAST_APP_SOCKET`, `RAST_HOST_SOCKET`, `RUST_LOG`.

### 4.6 Secrets

- Unit properties are readable by every local user (`systemctl show`, the
  D-Bus API). So no secret goes into `Environment=`, `--setenv` or
  `SetCredential=`.
- `RAST_APP_TOKEN` and the `RAST_<NAME>_CLIENT_*` variables go into
  `/run/rast-apps/<id>/env`, root 0400. systemd reads it as root at every
  start and restart; the unit shows only the file's path.
- The token is also `$CREDENTIALS_DIRECTORY/rast-app-token` (ramfs, only
  the unit's user reads it). New package versions read it there first and
  remove `RAST_APP_TOKEN` from their environment. The env var stays, so
  RAST AI 1.20.0 and RAST Web preview.6 run unchanged. A later RAST may
  drop it; `docs/APP-PACKAGES.md` says so.
- The token travels to the helper inside the `start` request, over the
  helper socket that only `rast.service` reaches. It never reaches an
  argv or a log line.
- `/proc/<pid>/environ` of the package is readable by its own uid and
  root only. `ProtectProc=invisible` hides RAST's from the package.
- The token stays one per app run in RAST, as today (`App::token`). A
  RAST restart makes a new one.

### 4.7 Lifecycle

| Event | What happens |
| --- | --- |
| RAST starts / package installed | `sync` → per app with a server: `prepare` → bind `host/host.sock` → `start` |
| Server crashes | systemd restarts it with backoff; RAST's next `status` shows `restarting` |
| Package updated or switched | `sync` sees another install: `stop`, then `prepare` and `start` with the new version folder. Data and user stay |
| Package removed | `stop`; data and user stay |
| RAST stops or restarts | `stop_all` asks `stop` for each; `BindsTo` stops the units anyway, also on a crash. On start RAST starts them with a new token |
| Helper restarts | Units keep running (they are systemd's, not the helper's). `/run/rast-apps` stays, so systemd's own restarts still read their files. RAST keeps the last status until the helper answers again |
| Helper off or old | Servers stay stopped (`needs: "helper"` or `"helper-restart"`); RAST asks `status` again every 30 s and starts them once it answers with `apps` |
| Duplicate | The unit name is fixed per app id; `start` stops a loaded unit of that name first |

### 4.8 Status and logs

- RAST asks `status` every 5 s while any app has a server, and on demand.
  It maps unit states to `ServerStatus` (no field removed):

  | Unit | `state` |
  | --- | --- |
  | `activating`/`start` | `starting` |
  | `active`/`running` | `running` |
  | `activating`/`auto-restart` | `restarting` |
  | `inactive`, `failed`, not loaded | `stopped` |

  `pid` = `MainPID`, `restarts` = `NRestarts`, `since` =
  `StateChangeTimestamp`, `lastError` = the exit (`exit status 1`,
  `signal KILL`) and the last journal lines. A new field `needs` says
  `helper` or `helper-restart` when RAST cannot start servers. A change
  publishes `app.server` (admins), so App Center updates live
  (`tests/event_kinds.rs` lists it).
- The server's output goes to its unit's journal, not to RAST's log:
  `journalctl -u rast-app-agent`. `docs/OPERATIONS.md` says so.

### 4.9 RAST's side

- **Supervisor** (`src/apphost/mod.rs`): two modes. Own-user mode
  (default) is §4.7. Same-user mode (§5) is today's loop, with the new
  folder layout so both modes share one path scheme.
- **Proxy** (`src/apphost/proxy.rs` `connect`): after connecting,
  `peer_cred().uid()` must equal the app's expected uid (the package user,
  or RAST's own in same-user mode); otherwise drop the connection before
  writing a byte. This defeats a symlink swapped in for `app.sock`. On
  `EACCES`, ask the helper's `open-socket` once per socket, then retry.
- **Host API** (`src/apphost/host_api.rs` `serve`): `host.sock` 0660 in
  `host/`; per connection, the peer's uid must equal the app's expected
  uid (axum connect info with `peer_cred`), then the token check as today.
  The socket path still picks the app; the token and the uid both bind it.
- **Grants**: `/v1/terminal/*`, `/v1/sandbox/*` and
  `/v1/users/{id}/window-sessions` answer 403 `not_granted` unless the app
  is in `PRIVILEGED_HOST_APPS` (app `agent` from package `ai-agent`).
  `/v1/migrate/ai` already checks `agent`. A manifest field for this is an
  open question (§11).
- **Window-only apps**: no host socket.

### 4.10 The helper's peer check

Recommended, as defense in depth. Besides the uid, a peer with RAST's uid
must run in `rast.service`'s cgroup: the helper reads
`/proc/<pid>/cgroup` (`0::/system.slice/rast.service`) of the peer, using
`SO_PEERPIDFD` to rule out a reused pid. Root stays allowed.
`RAST_TERMINAL_PEER_UNIT` names the unit (default `rast.service`; empty
turns the check off, for tests and development).

- It refuses other processes running as `rast`: a package server in
  same-user mode, `sudo -u rast` shells, cron jobs.
- A cgroup beats `MainPID`: RAST's helper calls come from its main
  process, but the backup snapshot and future helpers may not.
- `sudo -u rast rast terminal status` stops working; `sudo rast terminal
  status` (root) still works. `docs/TERMINAL.md` says so.

## 5. Without the helper

| Where | Behaviour |
| --- | --- |
| Helper off or old, setting off (default, prod) | App servers stay stopped. App Center: "App servers need the root helper: `sudo rast terminal enable`" or "… restart rast-terminal.service". Window-only apps work. RAST retries every 30 s |
| `app_servers_same_user = true` (`RAST_APP_SERVERS_SAME_USER=1`) | Today's mode: child processes as RAST's uid. At start RAST logs a warning: "app servers run as RAST's own user: they reach RAST's data and its root helper; for development only". App Center and `rast doctor` show it |
| `scripts/run-local.sh` | sets `RAST_APP_SERVERS_SAME_USER=1` |
| Tests | unit tests use a fake helper on a temporary socket (like the hardware tests); host API e2e tests call the routes directly (`App::for_tests`) and need neither mode |

The setting goes into `docs/CONFIGURATION.md` and
`deploy/rast.toml.example` (commented out), then
`scripts/sync-installer-assets.sh`.

## 6. Per-package impact

| Package | What changes | What to test |
| --- | --- | --- |
| RAST AI 1.20.0 (`agent`) | Runs as `rast-app-agent`; data chowned; sockets move to `app/`, `host/`; its 0600 `app.sock` needs `open-socket` until 1.21.0 sets 0660; logs in `journalctl -u rast-app-agent`; own `/tmp`; own 1 G memory cap; agent.db dumps as `sudo -u rast-app-agent` | A chat with a tool call; a root command as an administrator; a guest read-only command as a non-admin; the browser tool (Chrome's unit connects the DevTools socket now owned by `rast-app-agent`); a `.docx` in the viewer (LibreOffice unit, pre-created output file); a file over 10 MiB from RAST files; GitHub sign-in and a `gh` command (`GH_TOKEN` via host API 6); a live window in WordCraft; a reply that survives a RAST restart (kept runs); App Center Update to a new version |
| RAST Web preview.6 (`rastweb`) | Runs as `rast-app-rastweb`; data chowned; socket 0770 by the unit's umask, so no compat step; journal logs | Open a public page; site cookies kept after a restart; a download saved to Home → Downloads; a private address still refused |
| `code`, `pdfcraft`, `wordcraft` | No host socket any more; nothing else | Open each window; WordCraft saves and AutoSave |

Package changes, in rast-packages, released later through the catalog:

- RAST AI 1.21.0: `app.sock` 0660 (not 0600); token from
  `$CREDENTIALS_DIRECTORY/rast-app-token` first, then the env var, which
  it removes from its environment.
- RAST Web next preview: the same token reading.

## 7. Tests

Every task ends with `cargo fmt --all -- --check`, `cargo clippy --locked
--all-targets -- -D warnings` and its tests, run as `lufria` with
`TMPDIR=/home/lufria/.cache/rast-tmp`.

| Area | Tests |
| --- | --- |
| Request parsing | `terminal::tests::requests_are_strict`: good `app` actions; refused: extra fields (`user`, `path`, `property`, `command`, `unit`), ids with `/`, `..`, capitals or 41 characters, versions with spaces or quotes, absolute or `..` executables, tokens that are not 64 hex, env names outside the rule, env values with a newline, quote, `$` or backslash |
| Users | `terminal::apps::tests::{user_names_fit_31_characters, useradd_argv_is_fixed, foreign_users_are_not_adopted}` |
| Folders | `terminal::apps::tests::{prepare_makes_the_folders, prepare_is_idempotent, chown_walk_skips_links_hardlinks_and_mounts}` (as `lufria`, targeting its own uid) |
| Unit | `terminal::apps::tests::{unit_argv_is_fixed, env_file_cannot_gain_lines, executable_must_live_in_its_version_folder, status_maps_unit_states}` |
| Over the socket | `terminal::helper::tests::{app_ops_over_the_socket, sandbox_helpers_refuse_apps, peers_outside_rasts_unit_are_refused}`; the existing helper tests pass with the check off |
| Status line | `terminal::unit::tests::the_status_line_says_whether_the_helper_runs_app_servers` |
| Live (ignored, root) | `terminal::apps::tests::live_app_unit_on_this_server`: a throwaway app (`/bin/sh` script in a temp version folder, temp `data_dir`, bound to a test unit) runs as its user; inside it `/var/lib/rast` shows only its folders, `/run/rast-terminal` is gone, `host.sock` connects, `app.sock` is reachable by the test as group `rast`; `stop` leaves no unit and no files in `/run/rast-apps` |
| Supervisor | `apphost::tests::{own_user_mode_goes_through_the_helper, no_helper_means_no_app_servers, old_helper_asks_for_a_restart, same_user_mode_needs_the_setting, status_follows_the_helper, window_only_apps_get_no_host_socket}` |
| Peer checks | `apphost::proxy::tests::{app_socket_peer_must_be_the_package_user, a_closed_socket_is_opened_once_through_the_helper}`, `apphost::host_api::tests::host_api_refuses_other_peers` |
| Grants | `tests/api_e2e.rs::host_api_privileged_routes_are_for_granted_apps`; the existing host API e2e tests pass |
| Config | `config::tests::app_servers_same_user_from_file_and_env` |
| Kept | `apphost::tests::apps_get_only_the_oauth_clients_of_rasts_environment`, `restarts_slow_down_to_a_minute` (same-user mode) |
| Packages | rast-packages: `app::tests::{app_socket_is_group_reachable, token_from_the_credential_first}` (RAST AI), `tests::token_from_the_credential_first` (RAST Web) |

## 8. Tasks

| # | Task | Owner | Files | Done when | After |
| --- | --- | --- | --- | --- | --- |
| 1 | `app` request types, strict parsing, `APPS_VERSION` in `status`, status line | implementer | `src/terminal/{mod,unit}.rs` | `terminal::tests::requests_are_strict` (new cases), `terminal::unit::tests::the_status_line_says_whether_the_helper_runs_app_servers` | — |
| 2 | User names, `useradd`, adoption rules | implementer | `src/terminal/apps.rs` (new) | `terminal::apps::tests::{user_names_fit_31_characters, useradd_argv_is_fixed, foreign_users_are_not_adopted}` | 1 |
| 3 | `prepare`: folders, modes, setgid, descriptor-based chown walk, old sockets | implementer | `src/terminal/apps.rs` | `terminal::apps::tests::{prepare_makes_the_folders, prepare_is_idempotent, chown_walk_skips_links_hardlinks_and_mounts}` | 2 |
| 4 | Unit template, env and token files, `start`, `stop`, `status`, `open-socket`; `HostLauncher` serves them, other launchers refuse | implementer | `src/terminal/{apps,helper}.rs` | `terminal::apps::tests::{unit_argv_is_fixed, env_file_cannot_gain_lines, executable_must_live_in_its_version_folder, status_maps_unit_states}`, `terminal::helper::tests::{app_ops_over_the_socket, sandbox_helpers_refuse_apps}`; the ignored live test passes as root | 3 |
| 5 | Helper peer check by cgroup | implementer | `src/terminal/helper.rs` | `terminal::helper::tests::peers_outside_rasts_unit_are_refused`; all existing helper tests pass | 1 |
| 6 | Setting `app_servers_same_user`; `run-local.sh`; example config and installer assets | implementer | `src/config.rs`, `scripts/run-local.sh`, `deploy/rast.toml.example`, installer assets | `config::tests::app_servers_same_user_from_file_and_env` | — |
| 7 | Supervisor: own-user mode through the helper, retries, status mapping, `app.server` event, same-user mode behind the setting, no host socket for window-only apps | implementer | `src/apphost/mod.rs`, `src/terminal/mod.rs` (client), `tests/event_kinds.rs` | the `apphost::tests` supervisor tests of §7 | 4, 6 |
| 8 | Peer uid checks on both sockets; `open-socket` on `EACCES` | implementer | `src/apphost/{proxy,host_api}.rs` | `apphost::proxy::tests::{app_socket_peer_must_be_the_package_user, a_closed_socket_is_opened_once_through_the_helper}`, `apphost::host_api::tests::host_api_refuses_other_peers` | 7 |
| 9 | Host API grants for command and session routes | implementer | `src/apphost/host_api.rs`, `tests/api_e2e.rs` | `tests/api_e2e.rs::host_api_privileged_routes_are_for_granted_apps`; existing host API e2e tests pass | — |
| 10 | App Center: show `needs` (helper off or old) and `lastError` lines for an app server | ui-builder | App Center window | the notice shows with a fake status (UI test or `--scene` screenshot) | 7 |
| 11 | RAST AI 1.21.0: socket 0660, token from the credential | implementer | rast-packages `apps/ai-agent/src/app.rs`, `whats-new.ts`, `VERSION` | `app::tests::{app_socket_is_group_reachable, token_from_the_credential_first}`; release only with the maintainer's OK | — |
| 12 | RAST Web: token from the credential | implementer | rast-packages `apps/rast-web/server/src/main.rs` | `tests::token_from_the_credential_first` | — |
| 13 | Docs: `APP-PACKAGES.md` (the server program: own user, socket folders and mode, credential, journal), `TERMINAL.md` (`app` op, cgroup check), `OPERATIONS.md` (journal, dumps as the package user, drop-ins), `CONFIGURATION.md`, `ARCHITECTURE.md`, `CHANGELOG.md` | implementer | docs | coordinator review | 1-9 |
| 14 | Rollout on prod (§9) | coordinator | — | §9 checks pass; maintainer's OK for the helper restart | 13 |

Done (2026-12-06):

| Tasks | Commit |
| --- | --- |
| 1-5 (`app` request, users, `prepare`, unit and ops, cgroup peer check) | `6f0dafd` |
| 6-8 (setting, supervisor, peer uid checks) | `f43a275` |
| 9 (host API grants; the administrator rule deferred, §11) | `f43a275`, `9d87971` |
| 10 (App Center notice) | `31d54ae` |
| 11, 12 (RAST AI 1.21.0 and RAST Web read the credential; RAST AI sets 0660) | rast-packages `1d06bc0`, branch `fix/package-users` |
| 13 (docs) | the commit with this change |
| 14 (rollout) | open: §9 |

## 9. Rollout and rollback

One maintenance window. It restarts the root helper, which ends open
Terminal shells: the maintainer OKs it first. PR #12's `hardware` op needs
the same restart, so one restart covers both.

**Before:**

1. Dump RAST AI's database while `rast` still owns it, as for package
   releases: `sudo -u rast sqlite3 /var/lib/rast/apps/agent/data/agent.db
   ".backup '<dump folder>/agent-<stamp>.db'"`.
2. Record the owners for a rollback: `sudo find /var/lib/rast/apps -xdev
   -printf '%u:%g %m %p\n' > /root/rast-apps-owners-<stamp>.txt`.

**Steps:**

3. `~/rast-automation/deploy-build.sh` (backup, new binary, `rast.service`
   restart). The old helper does not answer `apps`, so both app servers
   wait; window-only apps work.
4. `sudo systemctl restart rast-terminal.service`. Within 30 s RAST sees
   `apps: 1`, creates `rast-app-agent` and `rast-app-rastweb`, moves the
   folders and starts both units.
5. Check:
   - `systemctl list-units 'rast-app-*'`: two units, `active (running)`.
   - `ps -o user,pid,cmd -C rast-ai-agent,rast-web`: users
     `rast-app-agent`, `rast-app-rastweb`.
   - `sudo ls -la /var/lib/rast/apps/agent /var/lib/rast/apps/agent/data`:
     owners as in §4.3; the helper's log lists no skipped files.
   - `sudo -u rast-app-agent test -r /var/lib/rast/rast.db` fails;
     `sudo -u rast-app-agent socat -u /dev/null
     UNIX-CONNECT:/run/rast-terminal/helper.sock` is refused.
   - Inside the unit:
     `sudo nsenter -t $(systemctl show -p MainPID --value rast-app-agent) -m ls /var/lib/rast /var/lib/rast/apps`
     shows only `apps/agent` and the version folder.
   - `rast terminal status` (as root): "runs app servers as their own
     users".
   - §6's checks for RAST AI and RAST Web; `tests/smoke.sh`.
6. Later, at any time: publish RAST AI 1.21.0 and the RAST Web preview;
   the maintainer clicks Update.

**Rollback:**

1. `sudo systemctl stop 'rast-app-*.service'`.
2. `rast.rollback-build` (previous binary). No database step: no schema
   changed.
3. Give the folders back: `sudo chown -R rast:rast
   /var/lib/rast/apps/agent/data /var/lib/rast/apps/rastweb/data` (`-R`
   does not follow links), `sudo chmod 0700 /var/lib/rast/apps/agent
   /var/lib/rast/apps/rastweb`, `sudo chmod 0750 /var/lib/rast/apps`.
   Compare with the owners file.
4. `sudo systemctl restart rast.service`. The newer helper serves the old
   RAST; restart it too only if wanted (shells end again).
5. The `rast-app-*` users, the empty `app/` and `host/` folders and
   `/run/rast-apps` stay; the old RAST ignores them. Removing them asks
   first.
6. If `agent.db` is damaged: restore the dump from step 1.

## 10. Security notes for the reviewer

- **Separation.** A package server has its own uid: the helper socket
  answers only RAST's processes (file mode, peer uid and cgroup), and the
  unit shows the package only its own folders, so `rast.db`, `secret.key`,
  `/etc/rast`, people's files, other packages' data and RAST's environment
  stay out of its view.
- **Host API command routes.** They run commands as root for the account id
  the app names; RAST AI applies its own rules for ordinary accounts
  (`guard.rs`, Chrome and LibreOffice units). Task 9 makes them RAST AI's
  only. RAST AI keeps that power by design, so its own isolation matters
  most for RAST Web and future packages. `/v1/files/*` still acts as any account for every app with a
  server; that trust stays.
- **No secrets in unit properties.** They are world-readable over D-Bus.
  Review that the token and client secrets appear only in
  `/run/rast-apps/<id>/{env,token}` and the request line.
- **The env file format.** Values are limited to a charset with no quotes,
  `$`, backslash, whitespace or newline, so a value cannot add a variable.
- **The chown walk** runs as root over a tree the package controlled. It
  uses descriptors, never follows links, stays on one filesystem, and
  skips multi-link regular files. Check it against a tree with a symlink
  to `/etc`, a hard link to a `rast`-owned file, a bind mount, and a FIFO.
- **Sockets.** RAST writes nothing to `app.sock` before the peer uid
  matches, so a symlink in `app/` gets nowhere. The package cannot write
  `host/`, so RAST's chmod of `host.sock` cannot be redirected. setgid
  folders are created by the helper; `rast.service`'s `RestrictSUIDSGID`
  does not block files inheriting a folder's group.
- **`open-socket`** chmods one inode, by descriptor, only a socket owned by
  the package user, only to 0660. Drop it once no catalog version chmods
  0600.
- **Users.** `useradd` gets a fixed argv; names come from the app id rule.
  Adoption requires the marker comment, so the helper never takes over an
  unrelated account.
- **Executable.** Resolved by the helper inside the version folder,
  owned by `rast` or root, not writable by others, and read-only inside the
  unit.
- **No orphans, no duplicates.** `BindsTo=rast.service` and fixed unit
  names. A helper restart leaves units alone.
- **Same-user mode** is opt-in, logged at every start, and shown in App
  Center and `rast doctor`.
- **Left open.** Package servers still reach loopback services (RAST's
  port, other local daemons) and the LAN, as today.

## 11. Decided and open

Decided by the maintainer on 2026-12-05:

| Question | Decision |
| --- | --- |
| System users | Static users `rast-app-<id>` through `useradd`, as planned |
| Without the helper | App servers stay stopped until the helper serves `apps`; same-user mode only for development (`app_servers_same_user`, `run-local.sh`) |
| Host API grants | Hard-coded: only RAST AI |
| Administrator rule for `/v1/terminal/*` | Waits. RAST AI runs root commands for ordinary accounts in three places (guarded read-only commands in `tools.rs`, document conversion in `convert.rs`, its browser in `browser.rs`). First those jobs get narrow helper routes with fixed templates, like the hardware probe; then `/v1/terminal/*` becomes administrators only |
| Logs | Each unit's own journal |

Still open:

1. **Egress.** Should package units deny the LAN or other loopback ports?
   RAST AI may use model servers there, so it would be per package.
2. **Surviving RAST restarts.** Keep stopping packages with RAST (this
   plan), or let them run on with a token kept on disk?
3. **Delete app data.** An App Center action that deletes a package's
   data and user, asking first.
4. **Docker apps share `<data_dir>/apps/<slug>`** with package app ids. A
   Docker app named like a package app would share its folder. Older than
   this plan; worth a guard.
5. **`sudo -u rast` habits.** Dumps of `agent.db` move to `sudo -u
   rast-app-agent`; `sudo -u rast rast terminal …` stops working with the
   cgroup check (root still works). The maintainer's notes need the new
   commands.

## 12. Where the code differs from this plan

- The administrator rule for `/v1/terminal/*` is deferred (§11); only the
  RAST AI grant is built.
- `prepare` also answers `skippedTotal` (the list in `skipped` is capped).
- `status` asks systemctl for `--timestamp=unix`.
- Same-user mode logs its warning at every start. App Center and `rast doctor`
  do not show it.
- The packages read the credential first and keep `RAST_APP_TOKEN` as the
  fallback; they leave the environment variable in place.
- `sudo -u rast rast doctor` shows the helper as not answering (cgroup check);
  run it as root.
