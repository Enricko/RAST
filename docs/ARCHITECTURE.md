# Architecture

RAST is a self-hosted server administration toolkit shipped as **one Rust
binary** with an embedded web desktop. This document describes how the pieces
fit together, where the security boundaries are, what lives on disk and which
resource limits apply. For configuration keys see
[CONFIGURATION.md](CONFIGURATION.md); for deployment procedures see
[INSTALL.md](INSTALL.md) and [OPERATIONS.md](OPERATIONS.md).

> Feature status and known limitations are tracked per release in
> [CHANGELOG.md](../CHANGELOG.md). 0.1.0 ships the complete 0.1 feature set:
> authentication, users, audit, jobs, events, backups, self-update, the File
> Station, Applications/Docker worker, Resource Monitor, Control Panel and
> Activity Logs.

## Design constraints

* **Single binary, no runtime dependencies.** The frontend is built with
  Node.js + npm at release time and embedded into the executable with
  `rust-embed`; the installed server needs neither Node.js nor a separate static
  file server.
* **No default credentials, no privileged web process.** The HTTP server runs
  as the unprivileged `rast` user. Docker operations are delegated to a
  separate worker unit that holds the `docker` group.
* **Boring storage.** Metadata in SQLite (WAL mode) on local storage, user files
  on a normal filesystem. No object store, no external database, no message
  broker.
* **One administrator-controlled deployment.** RAST is not multi-tenant SaaS:
  users are trusted to the extent the operator chooses, and the filesystem
  permissions of the service user are the final backstop.

## Runtime topology

```
                    Internet / LAN
                          │
                  TLS termination
             (Cloudflare Tunnel and/or nginx / Caddy)
                          │  HTTP, loopback only
                          ▼
              ┌───────────────────────────┐
              │        rast.service       │
              │  User=rast  Group=rast    │
              │  /usr/local/bin/rast serve│
              │  ┌─────────────────────┐  │
              │  │  Axum HTTP server   │  │
              │  │  (API + embedded SPA)│ │
              │  └─────────┬───────────┘  │
              └────────────┼──────────────┘
                           │  Unix socket /run/rast/worker.sock (0660)
                           ▼
              ┌───────────────────────────┐
              │     rast-worker.service   │
              │  User=rast-worker         │
              │  Group=rast               │
              │  SupplementaryGroups=docker│
              │  `rast worker`            │
              └────────────┬──────────────┘
                           │  /var/run/docker.sock (root:docker)
                           ▼
                    Docker Engine

        SQLite + files:                    user files:
        /var/lib/rast                      /srv/rast
```

The web server **never** opens the Docker socket and never runs privileged
commands. The worker accepts a strict JSON protocol with structured arguments
and executes only whitelisted `docker` / `docker compose` operations:
Compose lifecycle and logs for managed apps (always the `rast-<slug>` project
in `<data_dir>/apps/<slug>`), and for the Docker app's engine view
`start`/`stop`/`restart`/`rm --force` (never `-v`) and `logs` by hex container
id, `pull`/`image inspect`/`image rm` (never forced) by a validated image reference,
`image prune`, and `volume rm` (never forced) by a validated volume name.
Arguments that could look like options are refused, and `--` ends option
parsing before every image or volume name.

Container terminals (`container-exec`) are the one long-lived operation. The
worker re-inspects the container, refuses it unless it is running and passes
the terminal policy (not privileged, no host namespaces, devices, dangerous
capabilities, or bind mounts of system folders or the Docker socket), then
runs `docker exec -i -t <full id> sh -c <fixed script>` (bash when the image
has it, else sh) on a pseudo terminal it owns. After the JSON reply the same
connection carries binary frames `[kind u8][length u32 BE][payload]`: 1 data,
2 resize (cols, rows as u16 BE), 3 exit status (i32 BE), 4 close; payloads are
at most 64 KiB. At most 4 terminals run at once, a terminal without keyboard
input for 60 minutes is closed, and closing the connection hangs up the shell.
The web server bridges each session to a WebSocket (see `docs/API.md`).

A web app's terminal is the Web Apps socket's `terminal` request
(`src/worker/webapps.rs`), with the same frames after its answer. The worker
opens it only in `rast-web-<app>-<release>` as RAST made it: its labels name
the app, the release and this RAST's data folder, it runs as the folders'
owner (never root) on `rast-web` with every capability dropped and
`no-new-privileges`, without host namespaces or devices, and binds nothing but
the release's folder, the app's `/data`, its database socket and App Center's
runtimes (read-only). Then it runs `docker exec` with the app's user and, but
for an image of its own, `--workdir /app`; the container's own environment
gives the shell the app's variables.

### App package servers

The server program of an app package (RAST AI, RAST Web) runs under a system
user of its own, `rast-app-<app id>`, in a transient unit
`rast-app-<app id>.service`. `rast.service` does not start it: it asks the
root helper (`rast-terminal.service`, the `app` op) to prepare the user and
folders and to start the unit, then reads the unit's state every few seconds.
The unit sees only its own folders under the data directory, stops with
`rast.service`, and logs to its own journal. RAST and the program talk over two
sockets (`app/app.sock`, `host/host.sock`) and each side checks the other's
user after connecting. Command and session routes of the host API answer RAST
AI only. Without a helper that serves `apps`, the servers stay stopped; the
development setting `app_servers_same_user` runs them as children of RAST
instead. See [APP-PACKAGES.md](APP-PACKAGES.md#the-server-program) and
[TERMINAL.md](TERMINAL.md#app-servers).

Host API 12 adds two things for package servers, both inside `rast.service`.
Video encoders: the hardware broker (`src/hardware/`) hands out leases on the
devices the probe confirmed. An administrator grants each app package the
devices it may use (table `app_grants`, the CPU included); a lease reserves
slots on one device for one account's work, and RAST picks the device (NVENC,
VA-API, V4L2 memory-to-memory, then software; the least used device within an
API; an awake GPU before a sleeping one). Leases live in memory, end with the
app's server, the grant, the account's access or the device, and open no
device: `rast.service` keeps `PrivateDevices`. The broker reads the GPU
sampler's cache and calls no vendor library, so a lease keeps no GPU awake.
Rescan skips leased devices (the helper's `hardware` 3 skip list). WebSockets:
for the exact paths a signed manifest lists in `app.server.webSockets`, the
package proxy (`src/apphost/ws.rs`) upgrades the page's socket after the
sign-in and access layers, a same-origin `Origin` and the socket limits, takes
the CSRF token from the page's first message, then connects to the app's
`app.sock` and passes messages in both directions with size limits, bounded
queues and byte budgets. It re-checks the session and the account's access
every 60 seconds and at once on the matching events. Every other WebSocket
request to a package keeps going through the plain proxy, which drops
`Upgrade`. See [APP-PACKAGES.md](APP-PACKAGES.md) for the contract and
[API.md](API.md#hardware-admin) for the administrator routes.

Host API 13 adds browser sessions. The package's server asks `rast.service`
(`src/sessions/`, `src/apphost/host_sessions.rs`) for a session; RAST checks the
manifest, the administrator's `sessions` grant, the account's access, the
limits and a `video-encode` lease, and asks the root helper to start it
(`session` op, [TERMINAL.md](TERMINAL.md#browser-sessions)). The helper starts
three units from fixed templates: a net unit (pasta), a browser unit that runs
RAST's own program (`rast session browser`) as a user of the account's own, in
a network namespace that reaches only the public internet, and the package's
stream program as a user of its own slot. Nothing from a package reaches a
unit property, a path or a flag of the browser. The trust boundaries: the
package controls the browser only through the DevTools socket that its own
user alone can open; it reads nothing in the profile; the browser unit sees
neither RAST's data, the server's other folders nor the server's networks; the
stream unit sees the leased encoder, the X socket and its package's folder.
Sessions live in memory, end with the app's server, the grant, the account's
access, the lease or an administrator, and the helper removes what is left at
its own start.

Host API 14 adds the server's ID (`serverId` in `/v1/info`, from
`src/server_id.rs`) and the server's web apps (`src/apphost/host_webapps.rs`)
for an app package that declares `app.server.webApps` and that an
administrator allowed (`app_grants` permission `webapps`, bound to the app id
and package id like the sessions grant). Such a package lists and reads the
web apps (never their variables or databases), starts a deploy as Deploy does
(`studio::deploy::begin_by`, which names the package in the release), follows
it, and reads a fingerprint of an app's folder to deploy changed folders by
itself, as RAST Pro does. License verification stays in RAST Pro.

Two apps of RAST Pro have a server side in RAST: RAST Circuit Studio and RAST
Code. RAST asks the installed Pro server whether a license opens them
(`src/apphost/pro.rs`); RAST Code is asked for when a window opens and before
its program starts ([RAST-CODE.md](RAST-CODE.md)).

RAST Circuit Studio's window and simulator files ship separately. Its Core
broker (`src/circuit.rs`) checks the account, session and RAST Circuit Studio
grant, then asks the installed `rast-pro` package (app `pro`) for the server's
entitlement at `GET /api/pro/entitlements/circuit-studio` over the
peer-verified app socket. This sends only the app token, not a user identity.
Only HTTP 200 with `{"allowed":true}` grants access. A negative decision
returns 403; a missing or invalid answer returns 503. Active displays recheck
at least every ten seconds while idle. Core periodically stops revoked or
outdated simulators through `circuit.sock`, without needing permission to
start one. The worker (`src/worker/circuit.rs`) accepts only the Core peer,
runs a pinned image without networking and never mounts the account's home.
Project files are read and saved through File Station.

Compile & Run takes one Arduino C++ file (UTF-8, at most 64 KiB) and a board.
The worker (`src/worker/circuit/compiler.rs`) passes it on stdin to a container
that lives for one build: no network, no mounts, a read-only root and limits
on memory, processors, processes and time. The compiler image is pinned when
RAST is built (`RAST_CIRCUIT_COMPILER_IMAGE`) and loaded by the operator; it is
not part of the package, and without it the request returns 503. The worker
checks the 4 MiB flash image it gets back and puts it in the package's own
workspace for that board. Core (`src/circuit/compile.rs`) stops nothing until
the build succeeded and the account's session is still the one it started
from, so a failed build leaves the running simulator alone. Compiling does not
save the sketch: `.cpp` files are opened and saved through File Station, with
the same revision check as projects.

The app's circuit editor simulates without PICSimLab. `POST …/studio/run`
(`src/circuit/studio.rs`) takes the project's files, its diagram and a board,
builds first and changes nothing when the build finds mistakes, which it
returns by file and line. A mistake can name the header a project lacks, so the
window can offer it: a library's, or `tft_setup.h`, the settings of the screen
TFT_eSPI is built with. The worker (`src/worker/circuit/studio.rs`) keeps one
container for each account that has the editor open: the package's `lab/engine`
in an image pinned in Core and loaded from the package. It has no network, a
read-only root and one read-only folder of its own, where the worker puts the
flash, the diagram and the name of the run. So a changed sketch starts in the
container that is already there. An ESP32-P4 is run by a second program of the
package, Espressif's emulator (`lab/esp-emu`), which the worker adds to that
folder before the first sketch for one; only the editor has this board. `…/studio/prepare` gets that container and one
for the compiler ready when the window opens; both end after ten minutes
without use. The window talks to the engine through the display route, whose
bytes Core and the worker pass on without reading them. Projects are `.circuit`
files (JSON, at most 2 MiB), opened and saved like sketches. At most four
simulations run at once, PICSimLab's included.

Host API 16 is the app engine (`src/apphost/host_engine.rs`): an app package
that declares `app.server.engine` and that an administrator allowed
(`app_grants` permission `engine`) runs web apps through RAST. Such an app is
a `sandbox_projects` row whose `run_by` holds the package's app id. The engine
offers the steps of a deploy one by one, on the same functions Web Apps'
pipeline uses (`studio::deploy`), and the package decides their order. Every
step holds the app (`StudioManager::hold`) and then looks again at who runs
it, so a package and Web Apps never change one app at the same time: Web Apps'
own routes and pipeline refuse an app with a `run_by`
(`studio::changeable_project`, `deploy::begin_by`), and the engine refuses one
that is not the package's. `POST /api/studio/projects/{id}/take-back` empties
`run_by` again.

From host API 24 the engine also plans a project and builds it from a text, for
any language (`src/studio/images.rs` checks what a package sends). The worker
does both (`src/worker/builder.rs`):

- **The planner** is a small image RAST makes once: Railpack, with the list of
  versions it knows. It runs for a second per look, as nobody, without any
  right, with the release's folder read-only, and answers a plan as JSON.
- **The builder** is a container with BuildKit (`moby/buildkit`, pinned by its
  digest), one for each RAST. It starts for a build, has limits that leave room
  for the apps (three of four processors, half the memory, a quarter of the
  usual share while others want the processor), sees only the releases' folder
  (read-only) and stops after 15 minutes without a build. What it keeps for
  the next build is in a volume of its name, at most 10 GB, and goes oldest
  first. It asks the server's own name servers. It is privileged, as Docker's
  own builder is; what a project's build runs is in containers inside it,
  without those rights.

A build's Dockerfile, its ignore file and its variables go to the builder over
the standard input of `docker exec`; what it makes comes back over its output,
as an image for `docker load` or as a tar archive with the pages. The same
input tells the builder that somebody still waits: when it closes, the build
stops. `start_and_check` looks at where an app listens when it stays silent
(`/proc/net/tcp` in its container) and asks it there.

## Processes and systemd units

| Unit | Command | User / groups | Purpose |
| --- | --- | --- | --- |
| `rast.service` | `/usr/local/bin/rast serve` | `rast:rast` | HTTP API, embedded UI, SQLite, file storage, background jobs, backup scheduling, SSE event stream |
| `rast-worker.service` | `/usr/local/bin/rast worker` | `rast-worker`, primary group `rast`, supplementary group `docker` | Privileged Docker operations for the Applications app |
| `rast-domains.service` | `/usr/local/bin/rast domains` | `rast:rast` | The deployed web apps' domains and apps' web addresses alone (`apps_bind`), open while `rast.service` restarts or is stopped |

The units are installed from [`deploy/`](../deploy):
[`rast.service`](../deploy/rast.service),
[`rast-worker.service`](../deploy/rast-worker.service) and
[`rast-domains.service`](../deploy/rast-domains.service). The worker is
optional and only installed when Docker is present (or requested explicitly).

`rast serve` and `rast domains` both listen on `apps_bind`'s port
(`SO_REUSEPORT`, `studio::domains::listen`): the kernel hands new visitors to
whichever runs, so a stopped or restarting server does not take the apps'
domains with it. `rast domains` runs the same router
(`studio::domains::router` on a `studio::serve::Front`: database, settings and
the worker client), opens the database without migrating it (the server does
that), reads the block list again every 10 seconds, and answers a domain's
check with the answer kept in `settings` (`webapps.probeAnswer`), as the
server does. Apps in their containers keep running either way: the worker
runs them, not the server. Their database sockets
(`<data_dir>/webapps/<id>/mysql*/mysqld.sock`) are the server's relays; while
the server does not answer on `bind`, `rast domains` opens them in their place
(`studio::mysql::stand_in`), and lets go once the server has opened its own
again. A relay that closes removes its socket file only while the file is
still its own.

An app package whose manifest sets `app.server.outlivesRast` (an uptime watch)
runs in a unit without `BindsTo=rast.service`: RAST leaves it running when it
stops, and its next start replaces it with one that has a new token. A root
helper older than the field cannot read the request, so RAST starts that app
bound to RAST until `rast-terminal.service` restarts.

`rast.service` is the only unit with `[Install] WantedBy=multi-user.target` in
the default profile; the worker has `Wants=docker.service` (not `Requires`) so
boot does not fail when Docker is absent, and a `ConditionPathExists` guard
keeps it inactive in that case.

### Overload protection

A program that leaks memory stops a server without any program crashing: the
kernel throws out the code of all the others again and again, nothing gets on,
and even its OOM killer may never act. When it does, systemd stops the whole
service the program ran in, such as the terminal with everybody's shells. So
RAST acts earlier, on the one program.

The guard (`rast overload guard`) is a unit of its own, `rast-overload.service`,
because RAST may be among the programs that wait. RAST starts it through the
root helper with a fixed script (`unit.rs`), as a transient unit: root with only
`CAP_KILL` and `CAP_SYS_NICE`, no network, no devices, a read-only system, its
memory locked and `OOMScoreAdjust=-1000`. The two talk through
`/run/rast-overload` (root's, readable by RAST's group): RAST writes
`orders.json` and sends SIGHUP; the guard writes `state.json`, which RAST
follows with inotify.

**What it looks at.** `/proc/meminfo`, `/proc/pressure/*` and the cgroups'
own counters: every 2 seconds, and four times before a program that takes 2 GB
in a second could fill the memory. One look takes 0.08 ms. Memory that a program *needs* is
all it has without cached files. *Available* memory is not all free for the
taking: the files programs run from count as available, and a server without
them stands still. The guard keeps those, and 3 % of the memory, for the
others.

**What it does:**

| Short | Sign | What it does |
| --- | --- | --- |
| Memory | less than 40 % available, and a program that took 8 % or more in 15 minutes, or 16 % in a day | `memory.high` = what it has + what is left for it, long before it gets there. The kernel holds it at that ceiling whatever its speed |
| | it pushes against the ceiling and nothing is left, or others wait | the one program inside the unit gets SIGSTOP when the unit goes on without it (other programs in it, or somebody's terminal), and the unit room for the others. A service that is the program itself stays at its ceiling, with `memory.max` a little above: past that the kernel ends it alone, and what starts it again starts it again |
| | programs wait for memory (`full` ≥ 4–10 %) although some seems left | the one that took most gets no more, and later ceilings keep that distance |
| Disk | all wait (30 % of 2 seconds), one program does 60 % of the traffic, another waits 10 % of the time, while that disk is as busy as it says | half of what it did, a third when another one hardly runs; ×0.6 while others still wait, ×1.4 after a calm while. Left alone when that changes nothing. For a program that reads, or writes past the memory, that is `io.max`; for one that writes as most do it is `cpu.max`: as much of the processor as its share takes, more when it unpacks than when it copies |
| Processor | all cores busy for 8 seconds, one unit uses 40 % | niceness +10 for the one program in it, so that its neighbours go first. Between units the kernel is fair by itself |
| Processes | 2000 young processes of one name in a unit, or half of the server's maximum | `pids.max` = what the unit has; the young ones get SIGSTOP, and their neighbours room for 256 more |

**What it treats differently.**

- RAST, the ways in, Docker and systemd's own services are always left alone
  (`exempt.rs`), and so is what administrators never want limited. When one of
  those took the memory, others that took far less are not held for it.
- Databases may take nearly all there is, are never paused, slowed or ended:
  other programs wait for them. Virtual machines are never ended.
- Memory that belongs to no process (files in `/dev/shm`) is nobody's fault:
  the unit gets its ceiling, and nobody in it is paused.
- A program that an administrator let go on may take nearly all of it for an
  hour. When nothing is left it is held again, and that is told again.
- A container at the limit its owner gave it is no lack of memory.
- A program that writes is slowed where it writes, and never at the disk. What
  it writes waits in the memory, and the disk has it later; a limit on the disk
  slows only that, and whoever needs the disk in order waits until all of it is
  there. Docker does for each container: on a virtual server whose disk does
  80 MB/s, beside an install that writes many small files, making a container
  took 27 seconds as a rule, 31 (107 at most) with the install held by
  `io.max`, and 0.4 with it held by `cpu.max`, once the disk had caught up.
- How much a program writes is what reached the disks and what waits for them
  now, less what waited before. Its turns at the processor follow that, and two
  looks have to agree: one that deletes what it just wrote seems to write
  nothing for a moment. A compile after a copy, in the same terminal, has a
  whole processor again after some 12 seconds.
- While the disk works on what such a program wrote before, others wait however
  little it does: the guard judges afterwards.
- What a program that is done left to write holds nobody: the disk catches up.
- Waiting for a disk that has little to do is nobody's fault: some SSDs take a
  minute to say how warm they are, and the kernel counts whoever asked as
  waiting for the disk (`/proc/diskstats` tells the difference).

A paused program goes on when its memory fits again, after 10 seconds at
least and twice as long each time. One that is asked to end (Ctrl+C, a closed
terminal) is continued so that it can. The guard names a process by its number
and start time and signals through a pidfd, so a number that went to another
process is never hit.

**Why cgroup files and no drop-ins.** Writing `memory.high` takes effect at
once and needs no `systemctl daemon-reload`, which would wait for a server that
hardly runs. systemd writes its own values again when it reloads; the guard
sees that and sets its own. On SIGTERM it puts back what was there before. A
crash or an update leaves the limits: the next guard reads them from
`holds.json` and goes on.

**When the guard fails.** systemd starts it again after a second. After four
starts in two minutes it lifts everything it took over and begins afresh, notes
it does not understand are undone, and a unit that stood still while the guard
was ended goes on. RAST replaces a guard that wrote nothing for four minutes.
And should the kernel have to end a program after all, it ends that one only:
RAST's units have `OOMPolicy=continue`, so the terminals beside it stay open.

**Measured** with RAST installed on a virtual server with 4 GB, 4 cores and a
slow disk (100 MB/s; 2026-12-28), while visitors asked a page, a database, a web
terminal and an app with 450 MB of mapped files five times a second:

| In RAST's Terminal | Without the guard | With it |
| --- | --- | --- |
| a program leaks 200 MB/s | after 30 seconds nothing answers any more, RAST and SSH included | it is paused; the longest wait of any visitor is 20 ms, of typing in the terminal beside it 52 ms |
| a fork bomb | the terminal beside it stops answering, then both are closed | paused at 3200 processes; the longest wait beside it is 0.1 s |
| a disk copy without end | the database answers after 2.5 s (median), and 70 of 225 requests fail | the same for 6 to 12 seconds, then 8 ms |
| 200 busy threads | a page in the same service takes 1.7 s | 75 ms |

## Code map

| Path | Responsibility |
| --- | --- |
| `src/main.rs` | CLI parsing, `serve` bootstrap, `status`, `doctor`, user management, restore entry point |
| `src/config.rs` | Layered configuration (defaults → TOML → `RAST_*` env → CLI flags), validation, warnings |
| `src/state.rs` | Shared `AppState` (config, DB pool, secrets, event bus, jobs, monitor, storage, Docker client), maintenance timer |
| `src/server.rs` | Embedded static assets (`rust-embed`) in the brotli or gzip form the build made, cache headers, an ETag per form, CSP, SPA fallback |
| `src/encoding.rs` | How answers go out: the encodings a browser takes, JSON of 1 KB and more as gzip (all but `/api/auth/…`), files in pieces of up to 256 KB |
| `src/api/` | Axum router and handlers; auth, users, files, apps, monitor, jobs, logs, settings, backup, system, events |
| `src/auth/` | Argon2id passwords, opaque server-side sessions, CSRF, rate limiting and lockout, client-IP resolution, middleware |
| `src/storage/` | Safe path resolution, quota accounting, recycle bin, streaming file operations, shared-folder ACLs |
| `src/jobs.rs` | Persistent background job queue with bounded concurrency, progress reporting and cooperative cancellation |
| `src/events.rs` | In-process broadcast bus for Server-Sent Events (`/api/events`) |
| `src/monitor/` | One process-wide resource sampler (CPU, memory, disks, network, containers) and its GPU sampler (`gpu.rs`: its own task and cache, merge by PCI address, history, per-role redaction) |
| `src/docker/` | Worker-socket client, compose validation, deployment metadata |
| `src/studio/` | Web Apps: projects, releases (copy, build, check, switch, roll back), what RAST finds in a folder (`plan.rs`), `/app/<name>` (`serve.rs`), and domains of their own (`domains.rs`: DNS checks, and the `apps_bind` listener that serves nothing else), a project's `rast.toml` (`project_file.rs`), and public repositories (`git.rs`: addresses and branches; the fetch itself runs in a container), and a folder's fingerprint (`fingerprint.rs`), which an app package with the Web apps grant reads to deploy a folder that changed: RAST itself deploys only when someone presses Deploy. `tunnel.rs` finds the Cloudflare Tunnel that runs on this server: `cloudflared`'s status page on loopback (ports 20241 to 20245, asked only where a system account listens) says its ID, whether it is connected and its rules. RAST never reads its token or changes a rule. And `domains.rs` says at which stop a domain is on its way to the app (`name`, `nameservers`, `record`, `rule`, `tunnel`, `server`, `certificate`). `cloudflare.rs` adds DNS records with the administrator's API token (encrypted in `settings`), never changing one that is there. `dotenv.rs` reads a project's `.env` files for the Variables page; they reach the app with the copy of its folder, and its own Variables go before them as environment variables. Deployments that wait for Promote are `staged`; names under the base domain (`<slug>.<base>`, `<slug>--staging.<base>`) are served by the `apps_bind` listener. An app with a database (`mysql.rs`, table `web_app_databases`) gets one on its owner's MySQL server (made over that server's socket as root, from the owner's `client.cnf`) or on the server's (`src/server_mysql/`); each release keeps the one it was deployed with. RAST answers on `<data_dir>/webapps/<id>/mysql/mysqld.sock` (`…/mysql-server/mysqld.sock` for the server's), mounted read-only at `/run/mysqld`, passing each connection on. A release runs in the Terminal's image with App Center's runtimes, a language's official image (`plan::LANGUAGE_IMAGES`, the only ones the worker pulls), or the image its Dockerfile made (`rast-web-<id>:<n>`, labelled so it goes with the release). Containers are the worker's (`src/worker/webapps.rs`, socket `webapps.sock`); releases live in `<data_dir>/webapps/<id>/releases/<n>` |
| `src/server_mysql/` | The MySQL or MariaDB the server runs by itself, for web apps' databases and administrators' phpMyAdmin: SQL made out of checked names and run as root by the root helper (`root.sh`; the SQL goes in the environment, never in a command line), the sockets that pass a container's connections on (`relay.rs`), and phpMyAdmin's account, password and socket there (`phpmyadmin.rs`) |
| `src/worker/` | Privileged worker: Unix-socket JSON-lines server, whitelisted actions |
| `src/backup/` | Tar.gz backup archives (`db`, `config`, `users`, `apps` scopes), verification, restore, scheduling/retention |
| `src/packages/` | App Center: manifest schema and validation (`manifest.rs`), signed catalog fetch/verify with anti-rollback (`catalog.rs`), origin-checked downloads (`net.rs`), safe tar.gz/tar.xz/zip extraction (`archive.rs`), staged install, checks and atomic activation (`install.rs`), the sandbox for version checks (`sandbox.rs`), detection of the runtimes the operating system already has (`system.rs`) and of services the server runs by itself that App Center has an app for, such as its own MySQL (`host_service.rs`), installing and updating those with apt through the root helper, databases saved first (`host_update.rs` and its script `host_service.sh`), the login-shell PATH entry and runtime permissions (`shell.rs`), GitHub release inspection (`github.rs`), host detection, persistence and the `PackageManager` service (jobs, events, audit) |
| `src/hardware/` | Hardware detection: inventory of CPU, memory, GPUs, accelerators, V4L2 devices and disks read from `/sys` and `/proc` (`detect.rs`, `gpu.rs`, `disks.rs`), the codec test plan and unit argv (`video.rs`), NVML and V4L2 queries (`inspect.rs`), the root helper's probe (`probe.rs`), the cached `Hardware` service behind `GET /api/hardware` (`mod.rs`), and live GPU metrics: unprivileged sysfs readers (`readings.rs`), the sleep policy that keeps GPUs asleep (`watch.rs`), Intel engine counters through `perf_event_open` (`pmu.rs`), NVML metrics (`nvml.rs`, which also holds the library wrapper the probe uses), the program of `rast-gpu-metrics.service` (`metrics_unit.rs`), and the sample's types and the helper's side: device set, unit template, start or adopt, relay (`metrics.rs`); and phase 3's hardware broker: grants and slot settings (`grants.rs`), request checks, device choice and refusals (`broker.rs`), the lease table (`leases.rs`), the broker task and the activity log entries (`lease_service.rs`) |
| `src/apphost/` | App package servers: the unit and socket supervisor (`exit.rs`: the kernel says when a program ends), compressed copies of their windows' files (`copies.rs`), the proxy to `app.sock`, the host API over `host.sock` (`host_api.rs`, hardware routes in `host_hardware.rs`, sessions and chunked uploads in `host_sessions.rs`, web apps in `host_webapps.rs`), the WebSocket pass-through (`ws.rs`) and an app's web addresses of its own (`site.rs`: one public folder at names an administrator chooses, answered by the `apps_bind` listener) |
| `src/overload/` | Overload protection: the guard of `rast-overload.service` (`guard.rs`) with its decisions (`engine/`: `memory.rs`, `disk.rs`, `processor.rs`, `processes.rs`; tests play whole crises on a simulated server), what it reads and writes of the kernel (`kernel.rs`, behind the `World` trait of `world.rs`), which program inside a unit is the one (`family.rs`) and what is left alone (`exempt.rs`); RAST's side: starting it (`unit.rs`), following it, messages and choices (`service.rs`, `names.rs`, `words.rs`), and the files both share (`types.rs`) |
| `src/together/` | Several people on one desktop: the room of an account's connected pages and the one copy of its session (`mod.rs`), its changes piece by piece (`changes.rs`), texts typed in on several pages (`text.rs`) and shells shown on several (`shells.rs`) |
| `src/server_id.rs` | The server's own ID (`settings` row `server.id`), made once at the first start and kept for good; a package's license names it |
| `src/update.rs` | GitHub-Release self-update with checksum verification, DB backup, atomic binary replacement and rollback of the binary |
| `src/audit.rs` | Append-only audit log writer |
| `src/secrets.rs` | Master key at `<data_dir>/secret.key` and purpose-derived keys (CSRF, app-secret encryption) |
| `migrations/` | SQLx migrations compiled into the binary and applied at startup |

## Request flow

1. A browser talks to a TLS terminator (Cloudflare Tunnel, nginx, Caddy).
2. The proxy forwards HTTP to `127.0.0.1:8720` with `X-Forwarded-For` /
   `X-Forwarded-Proto` (and Cloudflare's `CF-Connecting-IP`). RAST only honours
   those headers when the immediate peer belongs to `trusted_proxies`.
3. Axum routes the request:
   * **public**: `GET /healthz`, `GET /api/bootstrap`, `GET /api/setup/status`,
     `POST /api/setup`, `POST /api/auth/login`;
   * **protected**: everything else under `/api`, behind the session + CSRF
     middleware; handlers additionally enforce object-level permissions
     (role, ownership, shared-folder ACL);
   * **static**: every other path serves the embedded SPA (unknown non-file
     paths fall back to `index.html`, so client-side routes survive a refresh).
4. Handlers use the DB pool, storage engine and job queue. Mutating endpoints
   write an audit record. Long operations (copy/move/delete trees, backups,
   deployments) are enqueued as jobs and report progress over SSE.
5. Responses that carry cookies set `Secure` automatically when `public_url` is
   HTTPS; static HTML is served with a strict Content-Security-Policy.

### Background work

* **Jobs** (`src/jobs.rs`): persisted rows in `jobs`, bounded concurrency
  (`RAST_JOB_CONCURRENCY`), progress throttled to one SQLite write per 250 ms,
  cooperative cancellation, stale-job recovery on startup.
* **Monitor** (`src/monitor/`): one sampler per process (not per browser tab),
  interval `RAST_MONITOR_INTERVAL_SECS`, published on the event bus and kept in
  a bounded in-memory ring buffer for `/api/monitor/history`. GPUs have their
  own task and history (`metric=gpu`); the snapshot copies the cache and does
  no I/O.
* **Maintenance timer** (`src/state.rs`): every ~5 minutes prunes expired
  sessions, old audit rows (90 days), finished jobs (30 days), login attempts
  (7 days) and expired sessions; the backup scheduler evaluates due backup
  schedules using the server's local timezone.
* **Backup scheduler** (`src/backup/schedule.rs`): schedules stored in
  `backup_schedules`, retention count configurable in the UI (it applies to
  the backups the schedule made); runs as background jobs so large archives do
  not block HTTP.

## Data flow: upload and download

* **Upload** is streamed: the request body is copied to the destination file
  while quota is reserved transactionally in `storage_usage`; the limit is
  `RAST_MAX_UPLOAD_BYTES` (and, for proxied deployments, the proxy's body
  limit — see [INSTALL.md](INSTALL.md)). Disconnects roll the reservation back.
* **Download** streams with `Range` support; the server never buffers whole
  files in memory.
* **Preview** is restricted by MIME type and served with `Content-Disposition:
  inline` plus a sandboxing CSP so user-supplied SVG/HTML cannot execute in the
  application origin.
* **Delete** moves the file tree into `.trash/<user_id>/<uuid>` and records it
  in the `trash` table; restore re-checks quota and conflicts.


## Access policy

Group policy lives in `groups`, `group_members`, `group_folder_rules`,
`group_app_rules` plus per-user `user_folder_rules`/`user_app_rules`
(migration `0004`, additive; migration `0005` keys folder rules by the stable
`shares.id` with `ON DELETE CASCADE`, so renames never touch rules). A single evaluator (`src/access/mod.rs`) is used
by API enforcement, storage resolution, SSE filtering, the `/api/auth/me`
launcher permissions and the admin Effective Access view, so the UI always
explains the decision the backend actually makes. Decisions are cached per
account/resource and invalidated by a generation counter after every committed
membership/rule/share change. Legacy `share_members` produces the fallback
level when no new rule grants access, which preserves existing access on
upgrade; share creators get no implicit grant. `src/access/review.rs` builds
the administrator views (paginated Effective Access with conflict
explanations, group member pages, group-deletion impact) on top of the same
evaluator and its pure precedence helpers. Read-only Applications/Backup
grants expose status metadata only (no environment values, container logs,
archive downloads or host paths); Resource Monitor container inventory is
redacted per account and per live sample. See `docs/GROUPS.md` for the full
contract.

## Live updates

One process-wide `EventBus` (`src/events.rs`) fans out to every authenticated
SSE connection (`GET /api/events`). Events carry a monotonic sequence number and
an authorization scope; the stream handler filters per principal and revalidates
the session every 20 seconds, so expiry, revocation, deactivation and role
changes close open connections. Clients (one connection per browser tab) detect
gaps, reconnect with backoff and refetch authorized snapshots.

Change sources:

* API mutations publish domain events after their database/filesystem change
  commits (files/quota, users/settings, jobs, backups, applications, appearance,
  audit).
* A bounded `notify` filesystem watcher covers only `storage_dir/homes` and
  `storage_dir/shared`, coalesces bursts and maps paths to authorized accounts
  (homes) or share members (shared); overflow triggers `files.resync`.
* A Docker reconciler compares managed application state after each of Docker's
  events (and now and then besides) and emits `app.changed`; application logs stream through a bounded admin-only SSE
  endpoint.
* The resource monitor samples once per process (~5 s) and broadcasts snapshots
  while a page is open. With nobody looking it takes only the totals that the
  history and the alerts need: no process list, temperatures or `docker stats`.

The frontend keeps a small shared store (`frontend/src/core/realtime.ts`) with a
query cache; windows subscribe to event kinds or cache keys, debounce bursts and
update only the affected view, preserving scroll, selection, filters and
unsaved forms.

## Several people on one desktop

While more than one page of an account is looked at, they are connected with
each other (`GET /api/desktop/live`, `src/api/together.rs`) and share one
desktop. `src/together/` holds a room per account, in memory, for as long as a
page is in it:

* **What lasts a moment** (pointers, a window that is dragged) is passed on and
  never kept. For a page on a slow line only the newest of it waits.
* **The session** (which windows are open, and where) has one copy at the
  server while it is used. Pages send the pieces they changed, never the whole,
  so two that change something at once keep both; the last writer of a piece
  wins. Pages that save over HTTP go through the same copy. It is written to
  the database at most every 0.7 seconds, and once more when RAST stops.
* **Texts** are kept in order: every page sends what it typed as a splice of the
  text it knows, the server moves it over what others typed since, and each
  page moves the others' splices over its own words on their way. All end with
  the same text, and nobody's words are lost, also those typed where somebody
  else takes text out (`text.rs`, `text.ts`). The server forgets a text when
  nobody is there. Pages remember whose words they have (`seen.ts`): one that
  typed while it was offline, or comes back to a file that was saved without it,
  puts its words and the others' together.
* **Shells** (`shells.rs`): RAST is the one viewer the root helper or the sandbox
  knows, and gives the output to every page that shows the shell.

The page's side (`frontend/src/shell/together/`) loads with the first other
page. Each screen keeps what belongs to its own person: the window they work in
stays in front, windows behind it take no focus, and a phone chooses its own
window.

Somebody who **visits** (`src/auth/visit.rs`, docs/API.md) is one more page of
the account, with a session of their own that reaches less. Because the
account's pages repeat what the others do, `src/together/closed.rs` keeps the
windows of apps that are closed to a visitor apart: nothing about them is taken
from the visitor, and nothing is told to them. A visitor with the same access as
the account sees every window; what is in the one of the app that let them in
stays with the account.

## The desktop loads in parts

The first script is the desktop: windows, taskbar, start menu, the shared
modules in `frontend/src/core/`. Every built-in app has two files that matter
here:

* `apps/<app>/app.ts` says what the app is (its name, icon, size, the files it
  opens) and is part of the first script. It imports types, small constants and
  `core/` only.
* `apps/<app>/index.ts` is the app itself with its style sheet, behind a dynamic
  `import()` in `mount`: the browser fetches it when the window opens.

`core/parts.ts` wraps these imports. Two seconds after the desktop is up it also
gets the remaining parts ready, one by one and at the lowest priority (the build
lists them in `<meta name="rast-parts">`): the browser reads and compiles the
scripts and keeps the sheets in its cache, so a first window opens at once, also
after an update replaced the files on the server.
Sheets of two apps may load in either order: a rule that changes another
sheet's class names both classes.

## Appearance storage

Per user in SQLite (`user_appearance` + `appearance_uploads`, migration 0003
adds `accent`, migration 0006 adds `widgets`, migration 0007 adds
`widgets_customized` and `taskbar_pins`, migration 0037 adds
`taskbar_position`): mode, accent id, wallpaper source
(bundled scene, private upload or solid colour), fit, position, overlay, the
enabled desktop widgets with their preferred position, whether the account ever
chose its widgets, its ordered taskbar pins and the taskbar's screen edge
(`bottom`, `top`, `left` or `right`) (JSON arrays checked by SQLite,
re-validated and sanitised on read). Wallpapers are validated by content
and stored under `<data_dir>/wallpapers/<user-id>/<uuid>.<ext>`; the owner-only
API serves them as `private, no-cache` with an ETag: every use revalidates with
the current session (304 for the owner), so another account signing in to the
same browser cannot reuse a cached copy. The client keeps only a small
per-user paint cache.

Writes are partial and explicit. `PUT /api/appearance` merges only the fields
it receives (serialised server-side, so concurrent partial saves from two tabs
never drop each other's field). The tray toggle and account menu send only
`{theme}`; the taskbar menu sends only `{taskbarPosition}`; the Appearance
editors (Control Panel → Appearance and Personalize) save automatically: a
change shows at once and, after a short pause, they send only the fields that
differ from the saved baseline. Saves run one at a time, a change made during
a save is sent right after it, and closing the editor saves what is still
waiting. The editor follows the saved appearance as it changes (the tray
toggle, the taskbar menu, another session), keeping edits that are not saved
yet on top of it, so an automatic save never undoes a change made elsewhere.
Nothing else is saved implicitly (no store subscription writes the theme). The client `AppearanceService` is scoped to the signed-in account: it
tracks whether its value is server-confirmed (`ready`), the account's own paint
cache (`cached`) or unknown (`error`, defaults for painting only), drops any
response that arrives after sign-out or an account switch, and the editors
refuse to open on an unknown state (Control Panel shows Retry instead).

## Desktop widgets

`frontend/src/shell/widgets.ts` renders System Health, CPU & Memory, Storage
and Network cards on the desktop (desktop menu → **Widgets…**). They read the
same data as Resource Monitor: one shared `MonitorFeed` loads
`/api/monitor/snapshot` and `/api/monitor/history`, then follows the existing
`monitor` SSE broadcast, so widgets add no polling and no new endpoint and get
the same per-account access check and container redaction. Feed states come
from the data itself: `loading`, `live`, `stale` (no sample for
`max(15 s, 3 × interval)`; the card dims and shows the age), `unavailable` (the
monitor reports it cannot sample, with its reason), `denied` (no Resource
Monitor access or a `403`; no data is requested) and `error` (retryable).
Positions are stored as fractions of the free desktop area. On every resize
the layout is worked out again from the desktop's size alone
(`frontend/src/shell/desktop-space.ts`): a card stays at its saved place when
that is free; otherwise it lines up in a tidy stack on its side of the desktop
(the outermost column with room, top first), never over icons, another card or
the taskbar, and is hidden only when there is no room at all. The card moved
last keeps its place first; the others follow from the top down, so a stack
keeps its order. Resizing the browser and back gives the same layout. Layout changes
are saved through the coalesced `saveWidgets` path, which sends only
`{widgets}`. An account that never saved a list (`widgetsCustomized: false`)
sees System Health (top right) and CPU & Memory (bottom right) if it may use
Resource Monitor; nothing is stored until the user changes them, and removing
both is stored as an empty list.

## Taskbar

Pinned applications are part of the account's appearance (`taskbarPins`,
default File Station, Resource Monitor, Control Panel) and follow it to any
browser. `frontend/src/shell/taskbar-order.ts` gives every pinned application a
fixed slot in the user's order: opening it shows its window(s) in that slot
instead of moving it, and windows of unpinned applications follow the pins in
opening order. Pin and unpin from a taskbar button's or desktop icon's menu;
changes are saved through the coalesced `saveTaskbarPins` path (`{taskbarPins}`
only). Buttons can be dragged into a new order (mouse, a long press on touch, or
Alt+Arrow keys): a new order of pinned apps is saved as the pin list, and open
windows of unpinned apps keep their new order for the session.

The taskbar can sit on any screen edge (`taskbarPosition`, from the taskbar's
right-click menu or the Appearance editors). It is applied as `data-taskbar`
on the document root; `frontend/src/styles/taskbar-edges.css` turns it into
`--desk-top/right/bottom/left` insets that windows, maximised windows, the
Start menu and panels, toasts, desktop icons and widgets keep clear of. On the
left or right the taskbar is a column of icon-only buttons.

## Storage layout

```
/usr/local/bin/rast                  binary (0755 root:root)
/usr/local/lib/rast/rast-<version>   previous binaries kept by the installer (rollback)
/etc/rast/rast.toml                  configuration (0640 root:rast)
/etc/rast/rast.env                   optional env overrides (0600 root:rast)
/var/lib/rast/                       data dir (0750 rast:rast; 0751 with packages_shell_path)
  rast.db  rast.db-wal  rast.db-shm  SQLite database (WAL)
  secret.key                         master key, 0600, generate-on-first-start
  backups/                           backup archives + pre-restore copies
  apps/<slug>/compose.yaml            managed Docker Compose definitions
  apps/<slug>/.env                    encrypted app secrets (rendered on deploy)
  tmp/                               transient backup/restore work dirs
  packages/                          App Center (0751 with packages_shell_path)
    runtimes/<id>/<version>/         one directory per installed version (readable by all
                                     users with packages_shell_path; 0750 otherwise)
    runtimes/<id>/current            symlink to the RAST default version
    bin/<executable>                 shims of official packages that follow `current`;
                                     first on every login shell's PATH via
                                     /etc/profile.d/rast-packages.sh
    imported-bin/<executable>        shims of imported (third-party) packages: after the
                                     system's own directories, never on root's PATH
    catalog/catalog.json(.sig)       last verified catalog (used when offline)
    compressed/<app>/<version>-<rev>/  brotli and gzip copies of an app window's files, made
                                     in the background and removed with the version;
                                     safe to delete (made again at the next start)
    .staging/  .trash/               install staging and removal, cleaned at start
                                     (a replaced version tree waits in .trash/displaced.*
                                     until the new one is recorded; restored after a crash)
/srv/rast/                           storage dir (0755 rast:rast)
  homes/<username>/                  per-user home, 0700
  shared/<name>/                     shared folders (ACL in DB)
  .trash/<user_id>/<uuid>/           recycle bin (root 0700, per-user 0700)
/etc/profile.d/rast-packages.sh      App Center bin/ first on PATH (0644 root, written by
                                     `rast packages path sync`; absent when packages_shell_path = false)
/run/rast/worker.sock                worker socket (0660 rast-worker:rast)
/run/rast/                           runtime dir (0750 rast-worker:rast)
```

`data_dir` must live on a local filesystem with working SQLite locking; network
filesystems (NFS/SMB) are not supported. `storage_dir` should preferably be a
separate volume. Losing `secret.key` invalidates sessions and makes encrypted
application secrets unrecoverable — it is included in `config`-scope backups.

## Database schema

All timestamps are Unix epoch milliseconds. Migrations are embedded in the
binary (`sqlx::migrate!`) and applied at startup; the current schema version is
reported by `rast status`/`rast doctor` and stored in `_sqlx_migrations`.

| Table | Purpose |
| --- | --- |
| `users` | Accounts: Argon2id hash, role (`admin`/`user`), quota |
| `sessions` | Opaque session tokens (SHA-256 hashed), TTL, revocation; an app window's session also records its app, the app that opened it and the role then (`window_app`, `window_caller`, `window_role`) |
| `window_consents` | Which app may open which app's windows on the server as an account (Control Panel → Profile) |
| `login_attempts` | Rate-limit and audit history for logins |
| `login_lockouts` | Failed sign-ins in a row per name and address, and the lockout they caused |
| `audit_logs` | Who did what, to which object, result, IP, detail |
| `settings` | UI-managed settings (registration flags, backup retention, …) |
| `shares`, `share_members` | Shared folders and per-user ACL (`read`/`write`/`admin`) |
| `storage_usage` | Quota accounting: used and reserved bytes per user |
| `trash` | Recycle-bin entries: original path, size, deletion time |
| `jobs` | Persistent background job queue and progress |
| `apps`, `app_deployments` | Managed Docker applications and deployment history |
| `backups`, `backup_schedules` | Backup archive metadata and recurring schedules |

**Migration policy:** migrations are forward-only. A newer binary may migrate an
older database automatically; an older binary refuses a database whose schema is
newer than it understands. Always take a backup before upgrading and read the
release notes (see [OPERATIONS.md](OPERATIONS.md#updates)).

## Security boundaries

| Boundary | Control |
| --- | --- |
| Browser ↔ TLS terminator | TLS terminated by the proxy; RAST only listens on loopback by default |
| Proxy ↔ RAST | Forwarding headers trusted only from `trusted_proxies` CIDRs |
| Browser ↔ package WebSocket | Only for paths a signed manifest lists; sign-in and access layers, same-origin `Origin`, no query string and socket limits before the upgrade; CSRF token in the first message, which RAST keeps; session and access re-checked every minute and on events; message sizes, messages in flight and bytes in flight bounded; the app's socket owner checked before a byte is written |
| RAST ↔ worker | Unix socket, mode 0660, group `rast`, optional peer-uid allowlist (`RAST_WORKER_ALLOWED_UID`, installer sets it), JSON-lines protocol, action whitelist, strict argument validation, timeouts; terminal sessions switch the connection to bounded binary frames |
| Browser ↔ terminal | WebSocket, admin only, same-origin `Origin` required, CSRF token in the first message, session re-checked every minute, terminal policy checked by the API and again by the worker, every session audited |
| Worker ↔ Docker | Worker is in the `docker` group — practically root-equivalent; it runs no shell and only whitelisted operations |
| RAST ↔ overload guard | Two files in `/run/rast-overload` (root's; RAST's group reads). The guard takes names and numbers of limits only (`deny_unknown_fields`, 256 KB, no path in a name) and refuses a file that does not parse; RAST's orders can lift a limit or end a program the guard itself holds, nothing else |
| RAST ↔ filesystem | Per-user roots resolved and canonicalised under `storage_dir`; traversal and symlink escapes rejected on every operation |
| RAST ↔ data dir | Contains the SQLite DB and master key; 0750 `rast:rast`, master key 0600 |
| RAST ↔ package sources | Official catalog accepted only with a valid Ed25519 signature from a trusted key and a sequence not lower than the last accepted one; artifacts downloaded over HTTPS from the catalog's allowed hosts (redirects re-checked), size and SHA-256 verified before extraction; extraction refuses absolute paths, `..`, devices and links leaving the version directory; extension records over 64 KiB and archives that would leave less than 512 MiB free are refused. Declared version checks execute the package's own files as the `rast` user, without a shell, in a sandbox: own process group (killed on timeout and after exit; `setsid`/`setpgid` denied), seccomp (no sockets, io_uring or ptrace), Landlock (read/execute only in the package and system library directories, write only to a scratch home, TCP denied), no core dumps, 64 MiB file limit, output to files. GitHub imports are third-party code: Landlock is mandatory for them, they are pinned to the inspected release and digests, bound to one repository and publisher (re-checked at install time and in the same transaction that records the install), and can never take an official package id or command name. Expired catalogs drive no installs |
| Secrets at rest | Master key file, encrypted app secrets (AES-256-GCM), session tokens hashed at rest |
| systemd sandbox | `ProtectSystem=strict`, `ProtectHome`, `PrivateTmp`, empty capability sets, syscall blacklist, `NoNewPrivileges`, memory caps (see units) |

The threat model and operator hardening checklist live in
[SECURITY.md](../SECURITY.md).

## Resource budget

Design targets for a small home-server deployment (a 2 vCPU / 2 GiB host is
plenty). Tune with systemd drop-ins and configuration keys.

| Resource | Default | Control |
| --- | --- | --- |
| Web server memory | soft 512 MiB, hard 1 GiB | `MemoryHigh`/`MemoryMax` in `rast.service` |
| Worker memory | soft 256 MiB, hard 1 GiB | unit drop-in |
| Tokio runtime threads | 2–4 (`available_parallelism` clamped) | `src/main.rs::worker_threads` |
| SQLite connections | 8 | `RAST_DB_MAX_CONNECTIONS` (1–64) |
| Background jobs | 2 concurrent | `RAST_JOB_CONCURRENCY` (1–8) |
| Monitor sampling | one sampler per process every 5 s | `RAST_MONITOR_INTERVAL_SECS` (1–300) |
| SSE fan-out | broadcast buffer of 256 events | `src/events.rs::BUS_CAPACITY` |
| Job queue | 128 pending | `src/jobs.rs::QUEUE_CAPACITY` |
| File descriptors | 65536 | `LimitNOFILE` in both units |
| Uploads | streamed, never buffered whole | `RAST_MAX_UPLOAD_BYTES` |
| Binary size | release profile: `opt-level=z`, thin LTO, stripped symbols | `Cargo.toml` release profile |

Disk growth comes from user files (`storage_dir`), backup archives
(`data_dir/backups`) and the trash directory. Backups are compressed tar.gz
archives; retention keeps the newest N archives per the schedule. Monitor the
host with `/api/system/info`, `rast status --json` and `df -h`.

## Failure modes and recovery

| Failure | Behaviour | Recovery |
| --- | --- | --- |
| Process crash / power loss | SQLite WAL replays on next start; interrupted jobs are marked stale and recovered at startup | `systemctl start rast.service`; check `journalctl -u rast.service` |
| Worker down / misconfigured | Docker features return "unavailable"; the rest of the app keeps working | `systemctl status rast-worker`; check `/var/run/docker.sock` and `docker` group membership |
| Disk full | Uploads fail with an explicit error; SQLite writes fail loudly | free space, then `rast doctor` |
| Corrupt config | Service refuses to start with the parse error in the journal | fix `/etc/rast/rast.toml`, `systemctl restart rast` |
| Proxy misconfiguration | 502/504 to the browser; `/healthz` still works from the host | fix proxy; see [INSTALL.md](INSTALL.md#reverse-proxy-and-tls) |
| Database corruption | `rast doctor` / restore integrity checks fail | restore from the newest verified backup ([OPERATIONS.md](OPERATIONS.md#restore)) |

## Build and release pipeline

1. `.github/workflows/ci.yml` builds the frontend once (Node.js 22 + npm),
   runs `cargo fmt`, strict `cargo clippy -D warnings`, `cargo test`, builds
   release binaries for both architectures on native runners (x86_64 on Ubuntu
   22.04, aarch64 on `ubuntu-24.04-arm`), lints the shell scripts and checks
   the embedded installer assets are in sync.
2. `.github/workflows/release.yml` runs on a `v*` tag (or manual dispatch),
   cross-checks the version against `Cargo.toml` and `CHANGELOG.md`, builds the
   binaries with the embedded frontend, publishes:
   `rast-linux-x86_64`, `rast-linux-aarch64`, `SHA256SUMS`, `install.sh`,
   `uninstall.sh` and `rast.toml.example`.
3. The release `install.sh` is pinned to its own tag and verifies the
   `SHA256SUMS` checksum of the downloaded binary before installing anything.

## Non-goals

* No plugin/extension system; the binary is the product.
* No multi-node clustering, shared-nothing replication or external database.
* No support for non-systemd init systems (manual installation is documented,
  but service management assumes systemd).
* No musl/static builds are published in 0.1.x (see
  [COMPATIBILITY.md](COMPATIBILITY.md)).
