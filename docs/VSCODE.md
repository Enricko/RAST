# VS Code

**VS Code** is an App Center package (`code-server`, app id `vscode`) from
the official catalog: [code-server](https://github.com/coder/code-server),
Visual Studio Code in the browser, in a RAST window. Each person works on
their own home folder, signed in with their RAST session.

The package holds code-server's own Linux release, unmodified, beside RAST's
window for it; its version is code-server's version. rast-packages looks for
a new stable code-server release every hour, verifies and smoke tests it,
and releases it, so App Center shows it as an update of VS Code
([apps/code-server](https://github.com/Enricko/rast-packages/tree/main/apps/code-server)).

## Who can use it

| | |
| --- | --- |
| Administrators | yes, once it is installed |
| Everyone else | only when an administrator allows **VS Code** in a group's (or one account's) application rules in Control Panel, like Terminal. It is denied by default |

It needs Docker (App Center → Docker, or `docker_enabled = true` with
`rast-worker.service` running). Without it the window says so.

## How it works

- **One code-server per person, in a sandbox.** Opening the window asks RAST
  to start the person's code-server (`POST /api/code/start`). RAST's Docker
  worker runs it in a container made like a
  [Terminal sandbox](TERMINAL.md#sandboxes-for-other-accounts), from the same
  `rast-shell` image: the home folder at `/home/<name>`, the shared folders
  the person may use at `/shared/<name>` ([below](#shared-folders)), and
  nothing else of the server (`/usr`, `/var`, `/boot` and the rest are the
  image's own, read-only), RAST's service account as the user (not root), no
  capabilities, `no-new-privileges`, a read-only system and the memory and
  processor cores administrators chose ([below](#memory-and-cores)). It has
  **no limit** on processes, and `/tmp` (in memory) has the kernel's usual
  size: builds and coding agents in its terminals start thousands of threads
  and write large logs there, and a full process table or `/tmp` breaks its
  terminals and previews. App Center's runtimes
  are on `PATH`, read-only, as in Terminal. The package's folder is mounted
  read-only at `/opt/code-server`. At most 8 run on the server at once.
- **No ports, no password.** code-server listens only on a Unix socket in
  `/run/rast/code/<user id>/sock/`, with its own password off
  (`--auth none`). Only RAST's web server can reach it: it checks that the
  socket belongs to the account that owns the home folders before it
  connects.
- **Served by RAST at `/code/`.** `/code/…` is proxied to the signed-in
  person's own code-server, never anyone else's. RAST's session checks and
  app policy apply first; requests that change something (and WebSockets)
  must come from RAST's own origin. RAST's own cookies (`rast_*`), the
  `Authorization` header and forwarding headers are never passed on, and
  code-server cannot set RAST cookies, clear site data or register a service
  worker scope beyond `/code/`. Its WebSockets are checked again every
  minute: signing out, being turned off, a role change or losing the grant
  ends them. A check that cannot tell (RAST starting, App Center not ready)
  ends nothing.
- **Network.** Administrators' code-servers are on Docker's network, so they
  can install extensions from [Open VSX](https://open-vsx.org/) and use
  `git` remotes. Everyone else's has **no network**, like Terminal sandboxes
  (a container on Docker's network could reach services on the server and
  its private networks); they can install an extension from a `.vsix` file
  in their home folder.
- **Coming back.** The window stays in the person's desktop session: after a
  reload, the next sign-in or on another device it opens again on the folder
  that was open in VS Code, and VS Code shows its terminals again, with what
  still runs in them.
- **The person's setup.** Settings, keybindings, snippets and extensions are
  in the home folder (`~/.local/share/code-server`,
  `~/.config/code-server`). What VS Code keeps in the browser instead (its
  layout, trusted folders, disabled extensions, profiles, recently opened
  folders, terminal history) the window saves to RAST for the account
  (`/api/code/browser-state`) and puts back before VS Code loads when the
  browser has another account's, none, or an older one: signing out and in,
  another browser or another device shows the same VS Code, and two accounts
  that use one browser each see their own.
- **Running and stopping.** A code-server runs **as long as its window is
  open** on the person's desktop, minimized too, also when no browser shows
  the desktop (the tab or the browser closed, the person signed out): the
  window stays in their desktop session. It stops 2 minutes after the window
  is closed and no tab shows VS Code (unless it is
  [kept running](#keep-running)), when the person loses the grant, is turned
  off or changes role, and when the package is removed or updated (the next
  window starts the new version).

## Keep running

Administrators have a **Keep running** switch in the window's title bar. With
it on, their code-server and everything that runs in its terminals (a build, a
coding agent) go on also when the window is closed, until they turn it off. The switch is the account's own, on every device.

What still ends it:

- a restart of the server (processes are not started again);
- an update or removal of VS Code in App Center;
- losing the administrator role, or being turned off;
- losing access to a shared folder it shows ([below](#shared-folders)).

A restart or an update of RAST does not: a code-server that runs stays as it
is, and what changed for new ones (limits, runtimes) applies when it next
starts: one started before this version keeps its old limits until its
window is closed and opened again. Start long jobs in VS Code's **terminal**: extensions
run in VS Code's extension host, which may end with the window.

Programs installed into `~/.local/bin` are on `PATH` in VS Code's terminals.

Other apps open a folder in it with `ctx.openApp("vscode", { path })` (a
folder in the person's home, or a shared folder they may use).

## Memory and cores

Control Panel → Settings → **App resources** sets the most each of one
person's apps may use: VS Code with everything that runs in it (terminals,
builds, extensions), the Android phone, Terminal, and App Center apps with
their browser sessions. It has one choice for administrators and one for
everyone else; an App Center app's own server, which everyone uses, gets the
larger of the two (no limit where either has none). Until someone chooses there
is **no limit**, as on a desktop computer: VS Code uses the server's memory and
cores as it needs. **No memory limit** and **Use all cores** can be chosen
again at any time; otherwise from 1 GB and 1 core up to what the server has.

- More memory and any change of cores apply to running VS Codes and Android
  phones at once; what runs in them goes on. Terminal gets them with its next
  window, other apps and browser sessions the next time they start.
- Less memory applies the next time a VS Code starts: Linux would end programs
  in one that uses more than it may have.
- No limit for a VS Code that runs gives it all of the server's memory and
  cores at once (Docker cannot take a limit away); it has none at all from its
  next start.
- They are limits, not reservations: several people share the server's memory.

A program that reaches the memory limit is ended by Linux (a Gradle build says
"daemon disappeared").

## Shared folders

VS Code shows the person's home folder and every shared folder they may use
side by side, as the roots of one workspace (**Home**, then each shared folder
by its name), so files are copied or dragged between them in VS Code's
Explorer. Each shared folder is at `/shared/<name>` in the container, the same
path as in RAST, also for terminals and builds.

- **The same access as File Station.** A shared folder the person may write in
  (write or admin access) is writable; one they may only read is mounted
  read-only, and VS Code shows its files read-only. Folders they have no
  access to are not in the container at all. Administrators have every shared
  folder, writable.
- **Access taken away stops VS Code.** Within a minute of a shared folder being
  deleted, or the person losing access to one or being moved to read-only,
  their VS Code stops (its terminals too), and starts without that folder
  the next time it is opened. Access given while VS Code runs shows when it next starts: the
  window says so.
- **Files are RAST's.** Files written in a shared folder belong to RAST's
  service account, as files written through File Station do. Shared folders
  have no quota, so nothing limits what is written there from VS Code. A
  shared folder whose name cannot be a mount target (a comma, a quote, a
  slash) is left out.
- **Workspace file.** The workspace is `/rast/RAST.code-workspace`, made by
  RAST each time VS Code starts and read-only: put settings in your user
  settings, not the workspace's.

## Safety notes

- code-server runs on RAST's own origin, so an extension's web views and
  anything code-server shows act with the person's RAST session in their
  browser. Grant VS Code only to people you would trust with Terminal, and
  install extensions you trust.
- Files it creates belong to RAST's service account on the server, as in
  Terminal sandboxes; the same storage-folder protections apply.
- The containers share the server's kernel, as all containers do.

## API

See [API.md](API.md#vs-code-app-id-vscode).
