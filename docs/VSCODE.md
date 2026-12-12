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
  `rast-shell` image: the home folder at `/home/<name>` and nothing else of
  the server, RAST's service account as the user (not root), no
  capabilities, `no-new-privileges`, a read-only system, `/tmp` in memory
  (512 MB), 2 GB memory (administrators: 4 GB), 2 CPUs and 1024 processes. App Center's runtimes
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
  ends them.
- **Network.** Administrators' code-servers are on Docker's network, so they
  can install extensions from [Open VSX](https://open-vsx.org/) and use
  `git` remotes. Everyone else's has **no network**, like Terminal sandboxes
  (a container on Docker's network could reach services on the server and
  its private networks); they can install an extension from a `.vsix` file
  in their home folder.
- **Coming back.** The window stays in the person's desktop session: after a
  reload, the next sign-in or on another device it opens again on the folder
  that was open in VS Code, and VS Code shows its terminals again, with what
  still runs in them. VS Code keeps its own layout in each browser, so on a
  new device the terminal panel may be closed: Ctrl+` opens it.
- **Stopping.** A code-server stops 30 minutes after its last window
  closes (unless it is [kept running](#keep-running)), when the person loses the grant, is turned off or changes role,
  and when the package is removed or updated (the next window starts the new
  version). Settings and extensions stay in the home folder
  (`~/.local/share/code-server`, `~/.config/code-server`).

## Keep running

Administrators have a **Keep running** switch in the window's title bar. With
it on, their code-server and everything that runs in its terminals (a build, a
coding agent) go on when the window, the browser or the computer is closed,
until they turn it off. The switch is the account's own, on every device.

What still ends it:

- a restart of the server (processes are not started again);
- an update or removal of VS Code in App Center;
- losing the administrator role, or being turned off.

A restart or an update of RAST does not: a code-server that runs stays as it
is, and what changed for new ones (limits, runtimes) applies when it next
starts. Start long jobs in VS Code's **terminal**: extensions
run in VS Code's extension host, which may end with the window.

Programs installed into `~/.local/bin` are on `PATH` in VS Code's terminals.

Other apps open a folder in it with `ctx.openApp("vscode", { path })` (a
folder in the person's home). Shared folders are not in the workspace yet.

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
