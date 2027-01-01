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
shows it with its recent output (256 KiB per shell). A shell ends when:

- it exits (`exit`, Ctrl+D);
- its tab is closed (× or middle-click; asks first when a program is still
  running in it);
- nobody has looked at it and it printed nothing for 24 hours;
- its owner stops being an administrator;
- `rast-terminal.service` stops (`rast terminal disable`, or a restart).

At most 8 shells can be open on the server at once.

## One shell on several devices

A shell shows on every page of the account that has the Terminal window open,
and each of them may type in it. RAST holds the one connection to the shell and
gives every page all of its output. The shell has the size of the window
somebody typed in last (as tmux does with `window-size latest`); the others show
that size, with smaller letters if they have less room. What a terminal answers
by itself (its colours, where the cursor is) comes from that one window only,
and so does what a program copies. A page on a slow line that falls behind gets
the latest output again and slows nobody down.

The tabs, their order and the shell in view are the same on every page; somebody
who typed in a shell in the last seconds keeps it in view.

## Using the window

- **New shell**: the **+** button, or double-click the empty part of the tab
  bar. The status bar at the bottom shows the shell's state, the screen size
  (columns × rows) and the text size.
- **Copy and paste**: select text and use **Copy** in the toolbar,
  Ctrl+Shift+C, or right-click → Copy. Paste with **Paste**, Ctrl+Shift+V or
  right-click → Paste. Plain Ctrl+C stays the shell's interrupt.
- **Pictures and files**: a copied picture (a screenshot) pasted with the
  paste key or Ctrl+V, and files dropped on the shell from your computer,
  are uploaded to `.cache/rast-paste/` in your home folder and typed as
  their paths, as a computer's own terminal types a dropped file's path.
  Claude Code shows such a path as the picture. Files dragged from File
  Station or the desktop are typed as their own paths. Ctrl+V with no
  picture on the clipboard stays the program's own key (vim, the shell). On
  a Mac, Ctrl+V reads the clipboard with your browser's permission; ⌘V
  needs none. On a phone, **Paste** in the toolbar brings a picture too.
  VS Code's terminals and RAST Code's do the same.
- **Text size**: Ctrl+= and Ctrl+- (Ctrl+0 goes back to 13 px), or the gear.
- **Settings** (gear): text size, colours (dark, light or the desktop's),
  cursor shape and copy on select. They are kept per browser.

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

## Browser sessions

The root helper starts and stops browser sessions for app packages that
declare `app.server.sessions` ([APP-PACKAGES.md](APP-PACKAGES.md), host API
13). RAST sends a `session` request, one JSON line each way, with one of three
actions. Only the root helper serves it; the Docker worker's sandbox helper
refuses it. Status shows `"session": 1` (`"sessions"` still counts open
shells).

```
{"op":"session","action":{"do":"start","app":"browser","package":"rast-browser",
 "version":"0.1.0","session":"s3f9a0c41d2b7e655","user":7,
 "userStamp":1780000000000,"kind":"browser",
 "width":1920,"height":1080,"scale":1,"audio":true,"locale":"en-US",
 "timezone":"Europe/Berlin","stream":"bin/rast-browser-stream",
 "encoder":{"device":"0000:01:00.0","api":"nvenc","element":"nvh264enc"}}}
{"op":"session","action":{"do":"stop","app":"browser","session":"s3f9a0c41d2b7e655"}}
{"op":"session","action":{"do":"status"}}
```

RAST sends values it checked or computed, never a package's text. Every field
is checked when the request is read, with no unknown field, and the helper
checks ranges, the package's version folder (the one the app's server unit
runs), the stream program (a regular file in that folder, owned by `rast` or
root, closed to writes by group and others), the locale, the time zone (a
regular file below `/usr/share/zoneinfo`, no link) and the encoder, and finds
the browser, the tools and the device nodes itself from its own reads. The
encoder `device` is a key from the helper's own read of `/sys` (a GPU's PCI
address) or `cpu`; `api` and `element` are `nvenc`/`nvh264enc`,
`vaapi`/`vah264enc` or `software`/`x264enc` or `openh264enc`.

`start` answers `{started: true, browserUid, streamUid, audio, browser:
{name, version}}`. Each step is undone in reverse when a later one fails, so
a refusal leaves no unit, namespace, folder or file behind. The helper never
runs a shell, and nothing from a request is a path, a flag or a URL; no log
line names a page.

| Refusal `code` | When |
| --- | --- |
| `unsupported` | a helper older than `session` 1 |
| `bad_request`, `bad_device` | a field failed its check; the device key names no node the helper found |
| `exists` | a unit, namespace or folder of that session exists |
| `session_exists`, `too_many_sessions`, `busy`, `low_memory` | the helper's own limits: 1 session per account and app, 4 on the server (or every stream slot of the app taken), 2 starts at once, less than 3 GiB available |
| `no_browser`, `no_pasta`, `no_xvfb`, `no_nft`, `no_ip`, `no_env`, `no_pulseaudio` | a requirement is missing (`no_pulseaudio` only turns the sound off) |
| `user_conflict` | a user of the name exists without RAST's marker comment or with another account's `userStamp`; a profile whose token does not match its marker |
| `profile_owner` | the profile is a link, has another owner or mode, or a new one was not empty; the marker file is odd |
| `profile_unmarked` | the profile exists without its `profile.owner` marker; the message says how an administrator clears it |
| `addresses` | the server's address list or route list is empty, odd or too long (`IPAddressDeny=` over 64 KiB) |
| `no_system_uids` | a new browser user is needed and fewer than 100 system uids are free |
| `disk` | at a start: the data disk has less free than max(2 GiB, 2 %), or the account's profile is over 8 GiB or too big to measure |
| `timeout` | the start passed its 80 second deadline and was undone |
| `cancelled` | a `stop` of the session arrived while its start ran; the start undid itself |
| `netns_failed`, `nft_failed`, `nft_mismatch` | the namespace, the ruleset, or its read-back |
| `uplink_failed` | pasta gave the namespace no address within 5 seconds |
| `unit_failed` | a unit failed to start, or its socket was missing at its deadline (20 seconds for the browser's, 10 for the stream's) |

**Users.** The helper creates or adopts them like the `rast-app-<id>` users
(own group, `nologin`, no home, a marker comment) and keeps them after a
session, since the browser user owns the profile: `rast-ses-<app>-u<account
id>` for each account's browser, `rast-ses-<app>-s<n>` for each of 4 stream
slots of an app, and `rast-ses-<app>-n<n>` for each slot's pasta (long app ids get `rast-ses-`
and 12 hex characters). A name taken by a user without the marker is
`user_conflict`.

**Three units.** Transient units, started with `systemd-run` from fixed
templates, each bound to the app's server unit (`rast-app-<app>.service`), so
they stop when it does. None restarts.

| Unit | Runs | As | Limits |
| --- | --- | --- | --- |
| `rast-session-<id>-net` | pasta, the uplink | the slot's net user, with ambient `CAP_SYS_ADMIN` and `CAP_NET_ADMIN`; pasta keeps `CAP_SYS_ADMIN` while it runs | `MemoryMax=256M`, `TasksMax=16`, `CPUWeight=50` |
| `rast-session-<id>-browser` | RAST's own `rast session browser`: Xvfb, PulseAudio, Chrome, the DevTools relay | the account's browser user | the account's App resources (`MemoryHigh` 90 % of `MemoryMax`, `CPUQuota`; none by default), `TasksMax=infinity`, `CPUWeight=50` |
| `rast-session-<id>-stream` | the package's stream program | a stream slot user | the same App resources, `TasksMax=infinity`, `CPUWeight=100` |

The browser unit joins the session's network namespace, without capabilities,
with `NoNewPrivileges`, a read-only system, private `/tmp`, `/dev` and IPC,
`ProtectProc=invisible`, an allow-listed `/run` (a fresh tmpfs with only the
session's folders), `IPAddressDeny` set to the deny list, and RAST's data,
storage, `/etc/rast`, `/etc/cloudflared`, `/etc/ssh`, `/etc/netplan`,
`/etc/NetworkManager` and `/etc/wireguard` out of sight. It runs RAST's own
binary (checked as for the probe), so Chrome's flags, its managed policy, Xvfb,
PulseAudio and the relay are RAST code that no package chooses. The stream unit
stays in the server's own network namespace, so clients on the server's
networks reach it: loopback, link-local, multicast and each of the server's own
addresses (alone, `/32` or `/128`) are denied, and it listens on no TCP port. It
sees only the leased encoder's device nodes (`SupplementaryGroups` for a
GPU's group), the session's settings, the X socket and the sound FIFO read
only, its own `stream/` folder, and the package's version folder read only.

**Folders.** Under `/run/rast-sessions/<app>/<session>` (a tmpfs, 0711,
the app folder 0750 for the package's group) the helper makes `config/`
(0755, root: `session.json`, the browser policy, `resolv.conf` and `hosts`),
`x11/` and `audio/` (browser user, stream group, 2750), `cdp/` (browser user,
the package's group, 2750: only the DevTools relay's socket `cdp.sock`, which
only the package's user can open), `stream/` (stream user, the package's group,
2750: the stream program's `stream.sock`) and `private/` (browser user, 0700:
the sound server's socket and the browser program's end reason). On disk,
`<data_dir>/apps/<app>/sessions/<session>/` (0711) holds `downloads/` (browser
user, the package's group, 2770), `uploads/` (the package's user, the
browser's group, 2750; the browser reads it only) and `cache/` (browser user,
0700: Chrome's disk cache, 256 MiB, on disk and not in the profile, gone with
the session). The profile is
`<data_dir>/apps/<app>/data/accounts/<account id>/profile` (0700, the browser
user's). The helper walks to it with `O_NOFOLLOW`, creates it empty with
`mkdirat` and `fchown` on the opened descriptor, and refuses one with another
owner or mode. Beside it the root-owned `profile.owner` holds
`<creation stamp of the account> <token>`: a random 128-bit token, also set as
the `trusted.rast.owner` extended attribute of the profile folder (only root
reads it; `cp -a` and `rsync -aX` keep it, so it survives a reboot and a
restore). A start reads the attribute by descriptor and refuses a profile
whose token differs (`user_conflict`). On a file system without trusted
attributes the marker holds `ino:<inode>` and the inode is compared instead.
The folders the unit mounts are the ones the helper checked: their device and
inode numbers go into `session.json`, and the browser program ends the session
with the end reason `profile-changed` when the mounted profile or cache is
another folder. `stop` stops the stream, browser and net units in that order,
deletes the namespace and both session folders, and keeps the profile and the
users: `{stopped: true}`.

**Network rules.** The browser unit's namespace is `rast-<session>` (`ip netns
add`). The helper reads the server's addresses (`ip -j addr`) and builds the
deny list: loopback, "this network", private ranges (10/8, 172.16/12,
192.168/16), carrier-grade NAT (100.64/10), link-local (169.254/16, which holds
the cloud metadata address), multicast and broadcast, and for IPv6 loopback,
unique-local, link-local, multicast and the IPv4-mapped, NAT64 and 6to4
prefixes, plus every address the server has with its on-link prefix (IPv4
from /16 to /32, IPv6 from /48 to /128; a shorter prefix counts as the address
alone). An empty, odd or oversized (over 1,024) address list refuses the start
(`addresses`). Inside the namespace the helper loads an nftables table
`inet rast` (`ip daddr` and `ip6 daddr` in the deny sets are rejected,
`output` accepts the rest; `input` drops everything except replies and IPv6
neighbour and router messages), reads it back with `nft -j list table inet
rast` and compares it with what it loaded; any difference refuses the start
(`nft_mismatch`, fail closed). The same list is `IPAddressDeny=` on the browser
unit and the net unit. The browser's `resolv.conf` names public resolvers
(Cloudflare's and Quad9's, IPv4 and IPv6; no search domain, no stub, no LAN
name) and its `hosts` holds `localhost`. The uplink is pasta (package `passt`)
in the net unit, which runs it as the slot's net user with the two
capabilities it needs to join and set up the namespace; once set up, pasta
keeps `CAP_SYS_ADMIN` while it runs, and the unit's `RestrictNamespaces`,
`SystemCallFilter` (which also names fanotify and io_uring) and
`ProtectProc=invisible` limit what that reaches. It joins through a holder
process the helper keeps in the namespace, as the same user, until the tap
has an address (waiting up to 5 seconds), copies the server's addresses and
routes in, forwards no port in either direction, maps neither the host's
loopback nor the guest address, and answers no DHCP or router advertisement
request. `status` also tells whether the server's addresses changed since a
start; the helper then adds the new addresses to that session's sets and never
takes any out.

`status` answers each session's three units (`active`, `inactive` or
`failed`), the end reason the browser program left (`sandbox`, `uplink`,
`display`, `crashed` or `profile-changed`), `addressesApplied`,
`downloadsBytes`, `profileBytes`, `usageTruncated` and `usageStale` (the
folders are measured on a thread of their own; a call that takes longer than
its 3 second budget answers with the last numbers and `usageStale: true`),
`unrecorded` (loaded `rast-session-*` units no record holds, which RAST stops
by name), `leftovers` (session folders a removal could not finish), the data
disk's free and total bytes, and the requirements (the browser
and its version, pasta, Xvfb, nftables, iproute2, `env` (it starts the
stream program), PulseAudio and the nftables version the read-back was
checked against). RAST asks at start and every 10
seconds while sessions run.

**Sweep.** No session of an earlier helper can be managed after a restart, so
when the helper starts it stops every `rast-session-*` unit, deletes every
`rast-<session>` namespace and removes every session folder, in `/run` and on
disk. Profiles and users stay.

**Restart.** Updating RAST does not restart the helper. A helper started
before `session` 1 refuses the action with `unsupported`, `GET /v1/sessions`
shows `helper: "old"`, and `rast terminal status` and `rast doctor` say
"starts browser sessions" once the helper serves `session`, and "browser
sessions after `sudo systemctl restart rast-terminal.service`" before. The
restart ends every open root shell, and sweeps sessions that run.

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
| Tools | Ubuntu 24.04 with bash, git, curl, python3 (venv, pip), the C toolchain (gcc, make, pkg-config, libc headers), nano, vim, tmux, htop, jq, sqlite3, zip and more; what Chromium and Firefox need to run, with fonts and Xvfb ([below](#browsers-and-system-packages)); App Center's runtimes (Python, Node.js, Go, PHP, Rust, Java, Clang, Flutter, …) read-only and first on `PATH` |
| Network | **none.** A container on Docker's network could reach services on the server and on its private networks (LAN, VPN), so sandboxes have no network at all |
| Privileges | runs as the account that owns the home folders (not root), no capabilities, `no-new-privileges`, read-only system files, `/tmp` in memory (programs may run from it, as from the home folder) |
| Limits | memory and cores as chosen for other users in Control Panel → Settings → App resources (none by default; a change reaches a running sandbox with its next window), no limit on processes; 4 shells per account, 16 on the server |

It needs Docker (`docker_enabled = true` and `rast-worker.service` running):
the Docker worker builds the image, starts the containers and runs the shells
(`docker exec`), serving them on `/run/rast/shells.sock` to the web server's
account only.

**The first time** anyone opens a sandbox, the worker builds the image
(`rast-shell:<hash>`, about 1.4 GB, from `src/sandbox/Dockerfile`); this
downloads Ubuntu packages and takes a few minutes. Terminal shows "Setting up
Terminal" meanwhile. A RAST update that changes the recipe builds a new image
the next time a sandbox opens.

<a id="browsers-and-system-packages"></a>
**Browsers and system packages.** Sandboxes, VS Code and RAST Code run in this
image, so its system is the same for every account and separate from the
server's: a package installed on the server with `apt` stays on the server.
The image has the libraries, fonts and Xvfb that Playwright lists for Chromium
and Firefox (WebKit's are left out for their size). The browsers themselves go
into the home folder: `npx playwright install chromium`, which needs a network
(administrators' VS Code and RAST Code have one).

No one is root in there, so `sudo`, `apt` and `apt-get` are small commands of
RAST's: asked to install packages the image has, they say so and succeed
(`npx playwright install-deps chromium` and `install --with-deps` go on);
asked for others, they name what is missing and fail. Everything else goes to
the real `apt-get`, and `sudo` with any other command is refused. To add a
package for every account, add it to the recipe.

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
