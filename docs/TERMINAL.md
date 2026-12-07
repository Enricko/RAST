# Terminal

The **Terminal** app gives shells in the browser, with a tab per shell:

- **administrators** get a **root shell on the server** (below);
- **other accounts** an administrator grants the app get shells in **their own
  sandbox container** ([Sandboxes for other accounts](#sandboxes-for-other-accounts)).

Root shells are **off** until the server owner turns them on from the server
itself:

```sh
sudo rast terminal enable    # install and start rast-terminal.service
sudo rast terminal status    # on/off, who the shells run as, how many are open
sudo rast terminal disable   # stop and remove it (open shells end)
```

`rast doctor` shows the same status. The uninstaller removes the service too.

## Who can use it

Root shells: only administrators. A group or per-account rule that allows
Terminal never gives a shell on the server, only a sandbox. When an
administrator is changed to a user or deactivated, their root shells end
(and the server checks every minute that every open root shell still belongs
to an active administrator).

A root shell controls the whole server, including RAST's own database and
secrets: anyone who can sign in as an administrator can do anything on the
machine. Use strong passwords for administrator accounts and keep their
number small. Every shell that is opened or closed is recorded in Activity
Logs (`terminal.open`, `terminal.close`); what is typed in it is not.

## Shells keep running

Closing the window, reloading the page or losing the network only
*detaches*: the shell keeps running on the server, and opening Terminal again
shows it with its recent output (256 KiB per shell). A shell opened in a
second browser window moves there; the first window says so and can take it
back. A shell ends when:

- it exits (`exit`, Ctrl+D);
- its tab is closed (× or middle-click; asks first when a program is still
  running in it);
- nobody has looked at it and it printed nothing for 24 hours;
- its owner stops being an administrator;
- `rast-terminal.service` stops (`rast terminal disable`, or a restart).

At most 8 shells can be open on the server at once.

Updating RAST does not restart the helper, so open shells survive updates.
To run a newer helper after an update, `sudo systemctl restart
rast-terminal.service` (this ends the open shells).

## How it works

The web server runs as the unprivileged `rast` account and cannot start a root
shell by itself. `rast-terminal.service` runs `rast terminal helper` as root,
unconfined (the shells are the point of it), and listens on
`/run/rast-terminal/helper.sock`:

- the directory and the socket belong to the `rast` group (`0750`/`0660`), and
  every connection's peer uid must be the `rast` account's (or root's) — the
  Docker worker account, also in that group, is refused;
- a peer with the `rast` uid must also run in `rast.service`'s cgroup (the
  helper reads `/proc/<pid>/cgroup` of the peer, checked against its pidfd).
  Root is allowed from anywhere. Other processes of the `rast` account
  (a `sudo -u rast` shell, a cron job) are refused, so `sudo -u rast rast
  terminal status` and `sudo -u rast rast doctor` show the helper as not
  answering; run them as root (`sudo rast terminal status`);
- `RAST_TERMINAL_PEER_UNIT` names the unit (default `rast.service`). An empty
  value turns the cgroup check off, for tests and for a development helper
  that runs as a normal user;
- the web server decides who is an administrator (and re-checks every
  minute while a shell is shown); the helper keeps each shell's owner and
  lets only that account list, reattach or end it;
- the browser connects with a same-origin WebSocket whose first message
  carries the session's CSRF token, like container terminals.

Each shell is a login shell (`bash -l`) of root on its own pseudo terminal,
with a clean environment (`HOME=/root`, a standard `PATH`, `TERM`,
`RAST_USER=<who opened it>`), so `/etc/profile`, `/etc/profile.d` (including
App Center's runtimes) and root's own profile apply.

RAST AI's `run_command` tool uses the same helper through a one-off
`run` request (for accounts that are not administrators, wrapped in a
read-only `systemd-run` sandbox as `nobody`, see
[API.md](API.md#ai-agent-app-id-agent); with that turned off, their Terminal sandbox
when they have one): one command in a fresh
login shell without a terminal (`TERM=dumb`, no pager, empty input), stopped
after its time limit with everything it started, answered with the exit code
and up to 64 KB of each output stream. Each call is allowed by the chat's
owner first. A helper started before this existed refuses `run`; restart it
once (`sudo systemctl restart rast-terminal.service`, which ends open
shells).

## Hardware probe

The helper also confirms the server's video codecs for the hardware report
([API.md](API.md#hardware-admin)). RAST sends `{"op":"hardware","action":{"do":"probe"}}`;
the request takes no other field, so nothing from the web server chooses a
device, path or command. Only the root helper answers it; sandbox helpers
refuse it.

The helper opens no device and loads no vendor library itself. It runs each
test encode or decode (GStreamer's `gst-launch-1.0`), and the NVML and V4L2
queries, in a locked transient unit named `rast-hwprobe-<scan>-<nn>`, started
with `systemd-run`:

- a dynamic user, not root;
- no network (`PrivateNetwork`, `IPAddressDeny=any`, Unix sockets only);
- `PrivateDevices`, with only the tested device node bound in;
- limits on memory, tasks and CPU weight, and a runtime limit of 15 seconds
  per test (10 for the queries).

A probe has a 120 second budget and at most 48 units. What the budget does
not reach is reported as `skipped`. One probe runs at a time.

Status shows `"hardware"` with the version of the `hardware` op the helper
serves: 1 for the probe, 2 for the probe and `metrics` ([GPU
metrics](#gpu-metrics)), 3 for both and the probe's skip list, 4 for those and
`nvidia-libs` ([NVIDIA libraries](#nvidia-libraries)). RAST asks for version 1 or higher before it probes, so
a helper at version 1 still confirms video codecs. `rast terminal status` and
`rast doctor` say "confirms video codecs, reads GPU load, rescans around
devices in use" at version 3, the same with "after `sudo systemctl restart
rast-terminal.service`" at version 2, "confirms video codecs, GPU load after
`sudo systemctl restart rast-terminal.service`" at version 1, and "video codec
checks and GPU load after `sudo systemctl restart rast-terminal.service`"
without `hardware`.

Version 3 lets the probe take a skip list for Rescan around leased devices:
`{"op":"hardware","action":{"do":"probe","skip":["0000:00:02.0","video11"]}}`.
`skip` is optional and holds at most 16 entries, each a PCI address or a V4L2
node name (`video<N>`). The helper checks every entry as a pattern and matches
it against its own read of `/sys`; a path, a render node or another field
makes the request malformed. A skip list only removes tests: the skipped
devices get no test encode and RAST keeps their earlier results (`"kept":
true` in the report). RAST sends it when apps hold leases on those devices.
With a helper below version 3 and leases present, Rescan answers 409
`in_use` ([API.md](API.md#hardware-admin)); `sudo systemctl restart
rast-terminal.service` enables the skip list.

Updating RAST does not restart the helper. A helper started before this
existed has no `hardware` in its status, and the hardware report shows
`helper-old` until it is restarted:

```
sudo systemctl restart rast-terminal.service
```

The restart ends every open root shell.

For development, `RAST_TERMINAL_SOCKET` moves the socket and
`RAST_TERMINAL_PEER_USER` names the account allowed to connect (the helper's
shells then run as whoever starts it).

## GPU metrics

The same `hardware` op has a second action, `metrics`, for Resource Monitor's
GPU cards ([API.md](API.md#gpus)). RAST sends it every monitor interval while
the server has an NVIDIA GPU or an Intel GPU with engine counters:

```
{"op":"hardware","action":{"do":"metrics","intervalSecs":5}}
```

`intervalSecs` is an integer from 1 to 60. A request with another value, a
string, a missing value or any further field (a device, path, unit or
command) is malformed, so nothing from the web server reaches a device or an
argument list. Only the root helper answers it; sandbox helpers refuse it.

The helper loads no vendor library and opens no device. It finds the GPUs and
their device nodes from its own read of `/sys`, starts or adopts the unit
below, reads the unit's `sample.json` and answers:

```
{"ok":true,"format":1,"unit":"running","restarts":0,"message":null,"sample":{…}}
```

- `unit` is `not-needed` (no GPU to read; a running unit is stopped), `starting`,
  `running`, `stale` (the sample is older than three intervals), `restarting`
  (systemd's backoff) or `failed`. `message` carries the last journal line of
  a failed or restarting unit, cleaned of control characters and cut at 240
  characters.
- The helper opens `/run/rast-gpu-metrics` and `sample.json` without following
  links, requires them to belong to the `rast-gpu-metrics` user, reads at most 64 KiB, and parses the file into a typed structure with
  bounds (at most 16 GPUs, percentages 0 to 100, known PCI addresses). It
  answers with that structure serialized again. The file's text reaches no
  message and no log. A sample that fails a bound is refused whole.
- Requests are served one at a time. A fresh sample for the same devices and
  interval is answered without running `systemctl`. The unit starts at most
  once every 30 seconds.

### The unit

`rast-gpu-metrics.service` is a transient unit that the root helper starts
with `systemd-run` from a fixed template, the first time RAST asks `metrics`
and the server has something to read. It runs RAST's own binary
(`rast hardware metrics --interval=N`, checked as for the probe: root-owned,
not writable by group or others). The command runs only inside this unit.
Properties, in short:

- The fixed system user `rast-gpu-metrics` (made by the helper like the `rast-app-<id>` users; own group, `nologin`, no home), `NoNewPrivileges`, no network, a read-only system, and
  RAST's data, people's files, settings and the helper's and Docker's sockets
  out of sight.
- `PrivateDevices` with only `/dev/nvidiactl` and the `/dev/nvidia<minor>` of
  each usable NVIDIA GPU.
- `@system-service` system calls, plus `perf_event_open` when an Intel GPU is
  read; `MemoryDenyWriteExecute`; `MemoryMax=96M`, `TasksMax=16`.
- No capabilities. `CAP_PERFMON` is added only for an Intel GPU while
  `perf_event_paranoid` is above 0. The unit opens its counters, then clears
  every capability set and checks that none is left (in its only thread: the
  command runs before any thread exists and refuses otherwise), before it
  loads NVML or writes a sample.
- `RuntimeDirectory=rast-gpu-metrics` (mode 0700): `sample.json` (0600) is
  owned by `rast-gpu-metrics` and readable by it and root; the helper reads it only when the folder and the file have that owner. It is replaced atomically and removed
  when the unit stops.
- `BindsTo=rast.service` and `After=rast.service`: the unit stops with RAST.
  After RAST starts again, its first `metrics` request starts the unit from
  the new binary, so an update never leaves an old unit behind.
- `Restart=on-failure` with a backoff of up to 5 minutes. The journal shows
  errors once per change and never values (`journalctl -u rast-gpu-metrics`).

The helper restarts the unit when the GPUs it reads or the interval change, or
when the sample has not changed for 60 seconds. A helper that restarts adopts
a running unit whose sample is fresh and matches. A sleeping NVIDIA GPU is not
woken: the unit skips it ([OPERATIONS.md](OPERATIONS.md#gpu-metrics)).

Status shows `"hardware": 2` (3 with the probe's skip list) once the helper
serves `metrics`. A helper from
before needs `sudo systemctl restart rast-terminal.service` (open root shells
end); until then the GPU cards show Intel's clock and NVIDIA's sleep state
only.

## NVIDIA libraries

The `hardware` op's fourth action, `nvidia-libs` (helper `hardware` 4), keeps
the video libraries of NVIDIA's driver in a folder RAST owns, for servers
whose distribution has no package at the loaded driver's version
([API.md](API.md#hardware-admin)). RAST downloads NVIDIA's installer itself
(HTTPS to `download.nvidia.com`, NVIDIA's checksum, at most 768 MiB) into
`<data_dir>/hardware-downloads/` and then asks the helper:

```json
{"op":"hardware","action":{"do":"nvidia-libs","version":"595.112.07",
 "arch":"x86_64","sha256":"<64 hex>","want":["encode","decode","cuda"]}}
```

`version` is a driver version (digits and dots), `arch` is `x86_64` or
`aarch64`, `sha256` is the installer's checksum and `want` is `["encode",
"decode"]`, with `"cuda"` after them when the system has no `libcuda.so.1` at
that version. Any other field or value makes the request malformed. Only the
root helper answers it; sandbox helpers refuse with `unsupported`.

The answer is `{"ok": true, "version", "files": [{"name", "size", "sha256"}],
"removed": [...]}`: the files kept and the old version folders removed on the
way. A refusal has a short `code` and one sentence:

| Code | When |
| --- | --- |
| `unavailable` | the NVIDIA module loaded now (`/sys/module/nvidia/version`) is not `version` |
| `not_found` | the data folder, the download folder or the installer is missing |
| `unsafe` | the download folder or the installer is not RAST's own plain file within the size limit (below) |
| `checksum` | the installer does not match `sha256` |
| `failed` | the unpack, the frame it returned or the folder write did not pass (the sentence says which), or the disk has too little free space |

The helper works through these steps, one request at a time:

1. It reads the loaded module's version and refuses any other.
2. It opens the installer below the data folder with `O_NOFOLLOW`, checks
   that it is a regular file owned by RAST's service account, within 768 MiB,
   and in a folder that account owns with mode 0700.
3. It copies the file into a sealed in-memory file (`memfd`, write, shrink
   and grow seals; an unnamed root-owned file in the data folder on a kernel
   without memfd) while hashing it. The hash must equal `sha256`, and that
   sealed copy, not the file on disk, is what gets unpacked.
4. It starts the unpack unit (below) with the sealed copy as input.
5. It checks the unit's answer again: a frame of named files, each an ELF
   shared object for the architecture, within its size cap, with at most 512
   MiB in all. Free space for the files is checked before anything is written.
6. It writes the folder, syncs it, renames it into place and walks it. The
   folder must hold exactly the libraries asked for.
7. It removes folders of other driver versions and leftover staging folders.

**The folder.**

```
<data_dir>/hardware/                  root:root 0755
<data_dir>/hardware/nvidia/           root:root 0755
<data_dir>/hardware/nvidia/<version>/ root:root 0755
    libnvidia-encode.so.<version>   libnvidia-encode.so.1 -> that file
    libnvcuvid.so.<version>         libnvcuvid.so.1 -> that file
    libcuda.so.<version>, libnvidia-ptxjitcompiler.so.<version> and their
      .so.1 links (only when `cuda` was asked for)
    SHA256SUMS  source.json         root:root 0644
```

The folder is written first as `.new-<version>` and renamed, so a stopped
request leaves nothing half done. Before every use the helper and RAST walk
`hardware`, `nvidia` and `<version>` with `openat` and `O_NOFOLLOW`: every
folder is owned by root and writable by root only, and inside it only the
listed root-owned 0644 files and the `.so.1` links that name their sibling
exist. Anything else leaves the folder unused. The probe removes the folders of
drivers other than the loaded one at its start (and the loaded one's when the
system itself has every library), except while an unpack runs.

**The unpack unit.** NVIDIA's installer and its shell header never run. The
helper starts RAST's own binary (`rast hardware nvidia-unpack --arch <arch>
--version <version> --want <list>`, read from the sealed copy on standard
input) in a transient unit `rast-hw-nvidia-unpack-<time>` with `systemd-run
--wait --pipe`: a dynamic user, no network (`PrivateNetwork`,
`IPAddressDeny=any`, Unix sockets only), `PrivateDevices`, `ProtectSystem=strict`,
`ProtectHome`, the data folder inaccessible, no capabilities, `NoNewPrivileges`,
`MemoryDenyWriteExecute`, a system call filter (`@system-service`, native
architecture only), `ProtectKernelTunables`, `ProtectKernelModules`,
`ProtectKernelLogs`, `ProtectControlGroups`, `ProtectClock`, `ProtectHostname`,
`ProtectProc=invisible` with `ProcSubset=pid`, `RestrictNamespaces`,
`LockPersonality`, `PrivateIPC`, `MemoryMax=256M`, `TasksMax=4`,
`RuntimeMaxSec=300` and no core dumps. It reads the installer's tar archive
(zstd payloads), picks the named libraries and writes them to standard output
as one frame. Its answer is larger than expected only if something is wrong;
the helper cuts it off at 512 MiB plus 64 KiB.

**Who uses the folder.** RAST's probe gives `LD_LIBRARY_PATH=<folder>` to
the NVENC test units only, after a walk that passes and only while the system
lacks a library the folder holds (the system's own libraries win). Nothing
under `/etc/ld.so.conf.d` changes, and `ldconfig` is not run.

A helper that started before `hardware` 4 refuses the action; the Hardware page
then asks for `sudo systemctl restart rast-terminal.service`. Without
Terminal turned on, NVIDIA's download is unavailable and the job says so.

## App servers

The helper runs the server program of each app package under a system user of
its own ([APP-PACKAGES.md](APP-PACKAGES.md#the-server-program)). RAST sends an
`app` request, one JSON line each way, with one of these actions:

| `do` | Fields | What the helper does | Answer |
| --- | --- | --- | --- |
| `prepare` | `app` | creates (or adopts) the user `rast-app-<app>`, makes the folders `apps/<app>/{data,app,host}` with their owners and modes, removes sockets of the older layout, and hands `data/` to the user once | `{user, uid, gid, rastGid, created, migrated, skipped, skippedTotal, dataDir}` |
| `start` | `app`, `package`, `version`, `executable`, `rastVersion`, `hostApi`, `token`, `rustLog?`, `env?` | runs `rast-app-<app>.service` with `systemd-run` from a fixed template (own user, own view of the data folder, without capabilities, memory limits, own journal) | `{unit, pid}` |
| `stop` | `app` | stops the unit and removes its secret files and stale socket | `{was}` |
| `status` | none | lists every `rast-app-*` unit | `{apps: [{app, active, sub, pid, restarts, since, exit, lines}]}`; `lines` holds the last 3 journal lines of a unit that is not running |
| `open-socket` | `app` | sets mode 0660 on the app's `app.sock` when its user owns it (for programs that set 0600) | `{changed}` |

Every field is checked when the request is read, and the helper builds paths
and the unit from its own settings and these checked values. The helper
takes `data_dir` and `storage_dir` from RAST's configuration
(`RAST_CONFIG`, default `/etc/rast/rast.toml`). `executable` must be a
regular file in the package's version folder, owned by `rast` or root and
closed to writes by group and others.

The token and the OAuth client variables (`env`: up to 16 names of the form
`RAST_<NAME>_CLIENT_ID` and `_CLIENT_SECRET`) go into files only root reads,
`/run/rast-apps/<app>/env` and `token`, never into the unit's properties. The
unit hands the token to the program as the credential `rast-app-token`.

`status` shows `"apps": 1` once the helper serves this op. `rast terminal
status` and `rast doctor` then say "runs app servers as their own users";
otherwise they say "app servers after `sudo systemctl restart
rast-terminal.service`". Until the helper serves `apps`, app servers stay
stopped. Only the root helper serves the op; the Docker worker's sandbox
helper refuses it. A restart of the helper leaves the app units running.

## Server folders in File Station

The root helper also serves File Station's **Server** location: the server's
own folders, from `/`, read and changed as root (`rast terminal status` and
`rast doctor` say "serves Server folders"). Administrators always have it; anyone
else only when an administrator allows **Server folders (root)**
(`server-files`) for the account or one of its groups in Control Panel. That
is a full root grant: the account can read and change every file on the
server, RAST's own database and secrets included, so give it only to people
you would give the root password.

What it does: browse, open, preview and download, upload, new folder,
rename, copy and move (within the server, and to and from Home and shared
folders), and delete **for good** (Server folders skip the recycle bin).
New files and folders are owned like the folder they land in (mode 644 and
755); a replaced file keeps its owner and mode; writing to a link writes its
target (`/etc/resolv.conf` stays a link). Copies into Home belong to RAST
and leave links and special files behind; their size counts against the
account's quota.

What stays put: the root folder and the top folders (`/etc`, `/usr` …),
RAST's data, storage and configuration folders and every folder holding
them cannot be deleted, moved or renamed there, and `/proc`, `/sys` and
`/dev` are read only. Every change is recorded in Activity Logs (`file.*`,
marked "as root").

After updating RAST, the helper serves files once it is restarted
(`sudo systemctl restart rast-terminal`; open root shells end). Until then
File Station shows no Server location.

## Sandboxes for other accounts

Administrators can give other accounts a terminal too: allow **Terminal** in a
group's (or one account's) application rules in Control Panel. It is denied by
default. Those accounts never get a shell on the server: each gets **its own
Docker container**, and every shell it opens runs inside it.

| | |
| --- | --- |
| Files | only the account's home folder, at `/home/<name>` (what it creates there shows up in File Station). No shared folders, nothing else of the server |
| Tools | Ubuntu 24.04 with bash, git, curl, python3 (venv, pip), the C toolchain (gcc, make, pkg-config, libc headers), nano, vim, tmux, htop, jq, sqlite3, zip and more; App Center's runtimes (Python, Node.js, Go, PHP, Rust, Java, Clang, Flutter, …) read-only and first on `PATH` |
| Network | **none.** A container on Docker's network could reach services on the server and on its private networks (LAN, VPN), so sandboxes have no network at all |
| Privileges | runs as the account that owns the home folders (not root), no capabilities, `no-new-privileges`, read-only system files, `/tmp` in memory (512 MB; programs may run from it, as from the home folder) |
| Limits | 1 GB memory, 2 CPUs, 512 processes per account; 4 shells per account, 16 on the server |

It needs Docker (`docker_enabled = true` and `rast-worker.service` running):
the Docker worker builds the image, starts the containers and runs the shells
(`docker exec`), serving them on `/run/rast/shells.sock` to the web server's
account only.

**The first time** anyone opens a sandbox, the worker builds the image
(`rast-shell:<hash>`, about 700 MB, from `src/sandbox/Dockerfile`); this
downloads Ubuntu packages and takes a few minutes. Terminal shows "Setting up
Terminal" meanwhile. A RAST update that changes the recipe builds a new image
the next time a sandbox opens.

Sandbox shells keep running across reloads like root shells. One container
per account holds all its shells (programs started in the background keep
running while any shell is open); it is removed after 15 minutes without a
shell, when the account loses access to Terminal (checked every minute), is
deactivated or becomes an administrator. Restarting or updating RAST's worker
ends the open sandbox shells. The home folder always stays.

**Quota.** RAST cannot limit what a shell writes while it runs. Opening a
shell counts the home folder again and refuses when it is over its quota.

**Safety notes.**

- Files a shell creates belong to the RAST service account on the server.
  Because a shell can set the set-user-id bit on its own files, the first
  sandbox also closes the storage folders (`<storage>/homes`,
  `<storage>/shared`) to other accounts on the server (mode `0750`).
- File Station refuses symbolic links and special files (pipes, sockets) a
  shell may create, so they cannot be used to read outside the home folder or
  to hang a download.
- The containers share the server's kernel, as all containers do. Grant
  Terminal to people you trust with code running on your server.

Opening and closing sandbox shells is recorded in Activity Logs like root
shells (with `sandbox` as the detail).
