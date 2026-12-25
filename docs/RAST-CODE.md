# RAST Code

**RAST Code** is the code editor of **RAST Pro** (package and app id
`rast-code`), opened by a license that includes it: a window that looks and
works like VS Code, with files, tabs, search, Git, terminals, tasks, a
debugger, notebooks, tests and VS Code's extensions. Other RAST apps can add
editors, panels and commands to it. The package is private and not in this
repository; this page is about what RAST does for it.

It stands beside two other editors: **Notepad** opens one text file quickly,
and [VS Code](VSCODE.md) is the original program in a window.

## Who can use it

On a server whose RAST Pro license includes RAST Code:

| | |
| --- | --- |
| Administrators | yes, once it is installed |
| Everyone else | only when an administrator allows **RAST Code** in a group's (or one account's) application rules in Control Panel, like Terminal. It is denied by default, since its terminals run the account's code |

RAST asks the installed RAST Pro each time a window opens and before the
server program starts (`GET /api/pro/entitlements/rast-code`, only the answer
`{"allowed":true}` opens it). Without a license the window shows what to do
instead. When a license ends, what is open stays until its window is closed,
so unsaved texts and running programs are safe.

Reading and saving files needs nothing else. Terminals, search in files, Git,
language servers and extensions need Docker (App Center → Docker, or
`docker_enabled = true` with `rast-worker.service` running); the window says
what it waits for.

Extensions come from [Open VSX](https://open-vsx.org), the open gallery, or from
a `.vsix` file. Administrators' containers can reach the gallery; everyone
else's have no network, so these accounts install from files. Extensions that
Microsoft allows only in its own products (Pylance, C/C++, Remote, Copilot) stay
there. When an extension wants an account (GitHub, GitLab), the person is asked
first; the button above the gear shows who uses which, and signs out.

Signed in to GitHub, a person clones their repositories by name and publishes a
folder as a new one; Git in the window, its terminals and extensions uses the
same sign-in. The sessions stay in the account's home folder
(`~/.local/share/rast-code/secrets.json`, readable by that account only).

Settings, keys, snippets and tasks are files in `~/.config/rast-code`, with VS
Code's names. Several sets of them, each with extensions of its own, are
profiles: they come from, and go to, another VS Code as `.code-profile` files.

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
- **What the program answers is data.** Terminals and extensions run beside it,
  so RAST hands on the contents of an answer and little else: no cookies, no
  redirects, no policies. Opened as a page it is closed off, and the browser
  runs none of it as a script or style sheet of RAST's.
- **Pages of extensions are closed off.** Some VS Code extensions show pages of
  their own ("webviews"). The window hands such a page to the program and shows
  it in a frame from `/api/rast-code/webview/<key>/`. There it runs its scripts
  and may use the web, in an origin of its own: it has no session, reads
  nothing of RAST's and keeps nothing in the browser. The key belongs to one
  session of the account and ends with it.
- **Running and stopping.** It runs while the window is open on the person's
  desktop, also when no browser shows that desktop. Two minutes after the
  window is closed it stops, once what runs in its terminals has ended. It also
  stops when the person loses the grant, is turned off or changes role, and
  when the package is removed or updated.
- **Memory and cores** are those of Control Panel → Settings → **App
  resources** ([VSCODE.md](VSCODE.md#memory-and-cores)).

## API

See [API.md](API.md#rast-code-app-id-rast-code).
