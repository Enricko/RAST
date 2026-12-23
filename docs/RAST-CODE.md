# RAST Code

**RAST Code** is RAST's own code editor (package and app id `rast-code`): a
window that looks and works like VS Code, with files, tabs, search, Git and
terminals. Other RAST apps can add editors, panels and commands to it. The
package is separate from this repository; this page is about what RAST does for
it.

It stands beside two other editors: **Notepad** opens one text file quickly,
and [VS Code](VSCODE.md) is the full program with its extensions.

## Who can use it

| | |
| --- | --- |
| Administrators | yes, once it is installed |
| Everyone else | only when an administrator allows **RAST Code** in a group's (or one account's) application rules in Control Panel, like Terminal. It is denied by default, since its terminals run the account's code |

Reading and saving files works on any server. Terminals, search in files, Git
and language servers need Docker (App Center → Docker, or `docker_enabled =
true` with `rast-worker.service` running); the window says what it waits for.

## How it works

- **The window is a page of RAST's own.** It reads and saves through File
  Station's API as the signed-in account, so rights, quotas and live updates
  are the ones the person knows from File Station.
- **One server program per person, in a sandbox.** What a browser cannot do is
  answered by `rast-code-server` from the package. RAST's Docker worker runs it
  in a container made [like VS Code's](VSCODE.md#how-it-works): the home folder
  at `/home/<name>`, the shared folders the person may use at `/shared/<name>`
  (read-only where they may only read), the package at `/opt/rast-code`, and
  nothing else of the server. Administrators' containers are on Docker's
  network, everyone else's have none.
- **No port, no password.** It listens on a Unix socket in
  `/run/rast/editor/<user id>/sock/`. Only RAST's web server reaches it, for
  the account that owns it, and its one WebSocket opens for RAST's own origin
  only: a page elsewhere never gets a terminal.
- **Running and stopping.** It runs while the window is open on the person's
  desktop, also when no browser shows that desktop. Two minutes after the
  window is closed it stops, once what runs in its terminals has ended. It also
  stops when the person loses the grant, is turned off or changes role, and
  when the package is removed or updated.
- **Memory and cores** are those of Control Panel → Settings → **App
  resources** ([VSCODE.md](VSCODE.md#memory-and-cores)).

## API

See [API.md](API.md#rast-code-app-id-rast-code).
