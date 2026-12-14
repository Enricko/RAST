# User guide

How to use RAST once it is installed: the desktop, each app, and the
settings that are yours. Server owners set RAST up with
[Installation](INSTALL.md) and keep it running with
[Operations](OPERATIONS.md).

- [Getting started](#getting-started)
- [The desktop](#the-desktop)
- [File Station](#file-station)
- [Mail](#mail)
- [App Center](#app-center)
- [RAST AI](#rast-ai)
- [WordCraft and PdfCraft](#wordcraft-and-pdfcraft)
- [Terminal](#terminal)
- [Resource Monitor, Docker, Backup Center and Activity Logs](#resource-monitor-docker-backup-center-and-activity-logs)
- [Web Apps](#web-apps)
- [Control Panel](#control-panel)

## Getting started

1. **The first administrator** is made on the server's command line (RAST
   has no default password):

   ```bash
   sudo -u rast rast user create-admin admin --password-stdin
   ```

2. **Sign in** at your RAST address (for example `https://desktop.example.com`).
3. **Turn on 2-factor sign-in**: Control Panel → **Profile** → 2-factor
   authentication, with any authenticator app. Keep the recovery codes
   somewhere safe.
4. **Add people**: Control Panel → **Users & Groups** → Create. Each account
   gets a home folder, a mail address (once Mail is set up) and its own
   desktop. Groups give several people the same shared folders and apps.

## The desktop

- **Windows** move, resize, snap and stay where you left them: reload the
  page or sign in from another browser and your windows come back, with
  their files, scroll position and typed text. Two tabs of the same account
  stay in step live.
- **Snapping** works as on Windows: drag a window's title bar to the left
  or right edge for half the screen, into a corner for a quarter, or to the
  top to maximize. Drag it near the top middle and a bar of layouts drops
  down: let go over a place in a layout. Hovering the maximize button (or
  pressing the Down arrow on it) shows the same layouts. Once a window
  snaps, Snap Assist shows your other windows in the free places: click one
  to put it there, or press Escape. Windows snapped together fill the
  screen; drag the line between two of them to resize both. Drag a snapped
  window away and it gets its old size back.
- **Desktop files** are the `Desktop` folder in your Home, as on Windows and
  macOS. Drag files from File Station onto the desktop (or back), onto a
  folder on the desktop, or around the desktop to arrange them; Ctrl or
  Shift picks several. Within your Home they move; to or from a shared
  folder they copy (hold Ctrl to copy, Shift to move). Drop files from your
  computer onto the desktop to upload them. Right-click the desktop for New
  folder, Paste and Upload files, or a file for Open, Cut, Copy, Rename and
  Delete (to the recycle bin). F2 renames and Delete deletes. Where each
  file sits is remembered in this browser.
- **App shortcuts** live in the same `Desktop` folder: each app on the
  desktop is a small `.desktop` file, so File Station shows them too. They
  show the app's icon and open the app; rename, move, copy or delete them
  like any file. Drag an app out of Applications onto the desktop, or pick
  "Add to desktop", to make one. The apps that were on your desktop before
  become shortcuts by themselves, in the places they had.
- **Applications** (the start button) opens the start menu: a search box
  at the top, every app your account may open in the middle, and a footer
  that stays in view with your account (click it for Account settings) and
  buttons for Personalize, Display settings, Keyboard shortcuts, About RAST
  and Sign out (the power button). Drag an app to the desktop or the
  taskbar to pin it. The search box
  finds apps, Control Panel pages ("firewall", "2fa") and files and folders
  in your Home by name; up and down move through the results and Enter
  opens the first. A file opens File Station at its folder with the file
  selected.
- **Applications** (the icon on the desktop) is a window with every app
  you may open, laid out like App Center: search at the top, **All apps**,
  the apps on the taskbar or on the desktop, and the groups Everyday,
  Developer tools, System and More apps in the sidebar. Switch between cards
  and large icons next to **Get more apps**. Right-click an app, or use its
  … button, to add it to the desktop or pin it to the taskbar.
- **Notifications** (the bell in the taskbar) collects what RAST and your
  apps tell you: updates, finished jobs, expiring certificates and more.
- **Widgets** are small cards on the desktop that each app brings, as on a
  phone: Resource Monitor (System Health, CPU & Memory, Storage, Network),
  File Station (My Storage), Mail (Inbox), Docker (Containers) and Backup
  Center (Backups), and App Center apps that offer one. Installing an app in
  App Center puts its main widget on your desktop by itself; uninstalling
  it takes the app's widgets away. Right-click the desktop and choose
  **Widgets…** to add or remove widgets (grouped by app), drag a widget by
  its title to move it, or select it and press Delete. You only see widgets
  of apps your account may open; a desktop holds up to 12.
- **Personalize** (right-click the desktop) sets the wallpaper (also your own
  picture, cropped per screen), light or dark mode, the accent colour,
  widgets and each screen's scale.
- **Phones** get a layout of their own, one app at a time.

## File Station

Your files: **Home** is yours alone; **Shared folders** are the ones an
administrator gave you or your groups.

File Station works like Windows File Explorer:

- **Back, Forward and Up** sit next to the address bar (also Alt+Left,
  Alt+Right, Alt+Up, Backspace and the mouse's side buttons). Right-click
  Back or Forward for the places you visited. Click the address bar, or press
  Ctrl+L, to type a path; the arrow after each folder lists its subfolders.
- **The navigation pane** on the left has **Quick access** (right-click a
  folder and choose **Pin to Quick access**), a folder tree for Home and each
  shared folder, the **Recycle bin** and your storage.
- **The command bar** has New, Upload, Cut, Copy, Paste, Rename, Share,
  Delete, Sort and View; **See more** holds the rest.
- **Views**: Details, List, Medium icons and Large icons (Ctrl+Shift+6, 5, 3
  and 2), with picture thumbnails in the icon views. Click a column heading
  to sort; folders come first.
- **Select** with a click, Ctrl+click, Shift+click, by dragging a box over
  empty space, Ctrl+A, or with item check boxes (View menu).
- **Cut, copy and paste** (Ctrl+X, Ctrl+C, Ctrl+V) work between folders,
  between File Station windows, and between Home and a shared folder you may
  change. Dragging moves within one place and copies to another; hold Ctrl
  to copy or Shift to move. A name that already exists in the destination is
  skipped, after File Station asks.
- **New folder** (Ctrl+Shift+N) makes "New folder" and lets you name it in
  place; **F2** renames in place.
- **Search** (Ctrl+F or F3) looks through the folder and its subfolders. In
  Server folders it filters the folder you are in.
- **The details pane** (Alt+P) previews pictures and text files and shows an
  item's size, dates and access; **Properties** (Alt+Enter) shows the same
  for several items at once.

- **Upload** with the button or by dropping files on the window; large
  files upload in parts, so reverse proxies with size limits let them
  through.
- **Open** a file in its app (double-click) or choose one with **Open
  with**. Pictures, PDFs and text files preview in place.
- **Copy, move and rename** with the toolbar, the right-click menu or
  drag and drop; long copies run as jobs you can follow.
- **Download** a file, or select folders or several items and download
  them as one **zip**. Right-click a `.zip`, `.tar`, `.tar.gz` or `.tar.xz`
  file and choose **Unzip here** to unpack it next to itself; links inside
  an archive are skipped.
- **Share links**: right-click a file or folder and choose **Share link…**
  to get an address anyone can open to download it, without an account.
  Pick how long it works (1 hour to 90 days) and, if you like, a password.
  **Share links…** under **See more** lists your links, how often each was
  downloaded, and stops a link at once. A link stops by itself when it
  expires, when the item is moved or deleted, or when your account loses
  access to it. Server folders can't be shared or zipped.
- **Deleted files** go to the **recycle bin** first, where you restore them
  or empty it.
- **Quota**: File Station shows the space you use and your quota.
- **Server** (administrators, and accounts an administrator allows with
  **Server folders (root)**): the server's own folders, from `/`, read and
  changed as root. Changes here skip the recycle bin, and every one is in
  Activity Logs, marked "as root". RAST's own folders and the top system
  folders stay put; `/proc`, `/sys` and `/dev` are read only.

## Mail

Mail is email on your own domain: your own address (`you@your-domain`),
plus any shared addresses (such as `team@your-domain`) given to you or your
groups, all side by side in one window. Write, reply, forward and attach
files, and send from any address you hold.

An administrator sets Mail up once in Control Panel → **Mail**; [Mail](MAIL.md)
explains every way to receive and send.

## App Center

App Center installs and updates what RAST can run. It works like an app
store: search at the top looks through everything, and the sidebar has
these pages:

- **Home**: a featured app, updates waiting for you and a few of each kind.
- **Apps** such as **VS Code**, **Android Emulator**, **RAST AI**,
  **WordCraft** and **PdfCraft**, and RAST's optional apps (Docker, Backup
  Center). **Browse Docker apps** opens the Docker app's one-click catalog.
- **Developer tools**: Python, PHP, Go, Node.js, Rust, Java, Kotlin, C/C++,
  Zig, .NET, Bun, Deno, Flutter/Dart and build tools, each in several
  versions, ready in Terminal shells. Filter by languages or build tools.
- **Server**: server components such as Docker Engine, LibreOffice and the
  firewall.
- **Installed**: everything on this server, with its version and size.
- **Updates**: updates ready to install (**Update all** installs them
  together), and newer releases the catalog has not checked yet.

Click a card for its page: **Install**, **Update**, other versions (**Make
default**, **Remove**) and details. Every package comes from a signed
catalog and is checked before it runs. Administrators, and groups an
administrator allows, manage packages; everyone else sees what is there.

## RAST AI

An AI assistant in a window, installed from App Center.

**Setting it up** (administrators): RAST AI → Settings → **Providers**.
Connect any of 26 providers with an API key, or sign in with a plan
(ChatGPT, for example); add several accounts to one provider and RAST AI
moves to the next when one reaches its limit. **Quota** shows each
account's limits; **Limits** sets weekly and spending limits per account;
**Usage** and **Prices** show what each chat cost.

**Chatting**

- Type in the box; `/` lists commands. Attach files from your computer or
  your RAST files.
- Under the box, choose the **model** (or a tier such as Fast or Strong),
  the **effort**, and what RAST AI may do without asking: **Ask every
  time**, **Allow reading files**, **Allow file changes**, **Allow files,
  the web and apps**, or **Allow everything**.
- RAST AI reads and writes your files, browses the web in a sandboxed
  browser, runs commands (administrators only), makes pages, documents and
  pictures (they open in the panel beside the chat), and asks you when it
  needs an answer.
- **Agents** and **Skills** (Settings) are your own helpers and recipes;
  **Memory** keeps what RAST AI should remember between chats; **GitHub**
  connects your GitHub account.
- The chat list holds the last 7 days and your pinned chats. **Show older
  chats** brings the rest, and the search finds every chat, its words too.

**Working in your apps**: ask RAST AI to write a report in WordCraft and it
opens WordCraft on your desktop and writes there while you watch. You can
type in the same document at the same time — RAST AI waits until you pause
and takes your changes into account. Close the browser and it carries on in
WordCraft on the server; the document comes back into your window when you
open RAST again, exactly as it was. Several chats share one WordCraft,
taking turns, each in its own document.

## WordCraft and PdfCraft

Word-style documents (`.docx`, `.odt`, `.md` and more) and PDFs, installed
from App Center.

- **Open** a document from File Station (double-click or **Open with**), or
  with the app's own **Open**, which shows your RAST files.
- **Save** writes back to that file; **Save As** and exports ask for a
  folder in your RAST files.
- **AutoSave**: a document with a file saves itself about 2 seconds after
  you stop typing. Turn it off and on with the **AutoSave** switch — in
  WordCraft it is WordCraft's own switch, at the top left; in PdfCraft it is
  in the window's title bar. The window remembers your choice.
- **Fonts**: WordCraft gets Google Docs' fonts and fonts that measure
  exactly like Word's (Times New Roman, Arial, Courier New, Calibri,
  Cambria), so documents keep their lines and pages. An administrator can
  add more font files to the server's `fonts` folder (`/var/lib/rast/fonts`),
  for everyone.
- **The first start** downloads the app (about 70–120 MB); after that it
  starts in seconds from your browser's cache.

## Terminal

Shells in the browser, in tabs that survive a reload, with copy and paste
(Ctrl+Shift+C / Ctrl+Shift+V or right-click) and settings for text size,
colours and cursor under the gear.

- **Administrators** get root shells once the root helper is on
  (`sudo rast terminal enable` on the server).
- **Other accounts** an administrator allows get a sandboxed shell of their
  own, without network access.

See [Terminal](TERMINAL.md) for the details.

## Resource Monitor, Docker, Backup Center and Activity Logs

- **Resource Monitor**: live CPU, memory, swap, disks, network and
  containers, with a page for each on the left. **Overview** shows the
  whole server at a glance and lists anything close to a limit; select a
  gauge to open its page. Chart pages switch between **1 hour**, **24
  hours**, **7 days** and **30 days** (RAST keeps 30 days of history, so the
  charts survive a restart); point at a chart for exact values. **CPU** shows
  every core and temperatures where the hardware reports them, **Memory**
  what uses it, **Storage** each volume and disk device, and **Network** each
  interface. Administrators also get **Processes**, the busiest processes by
  CPU and memory. A server with a GPU also shows one card per GPU with its load,
  video memory, temperature and power where the GPU reports them. A GPU that is
  asleep shows "Asleep", and an idle one "Idle"; load that starts while a GPU
  rests can take up to 30 seconds to show.
- **Docker**: run Docker Compose stacks; start and stop them and read
  their logs. A RAST app opens as its own page with **Overview**, **Logs**
  and **History**. Docker work goes through RAST's own worker, separate from the web
  server. **App catalog** installs well-known apps in one step: pick
  Nextcloud, Jellyfin, WordPress, Gitea, Uptime Kuma, Syncthing, Navidrome,
  Paperless-ngx, Grafana or Stirling PDF, check the port and the admin
  password RAST suggests, and press Install. RAST downloads the images,
  creates the app's database passwords itself and starts it; the app then
  shows under Containers like any other.
- **Backup Center**: back up RAST's database and configuration, and
  optionally the server itself for a full rollback; schedules and how long
  backups stay. See [Operations](OPERATIONS.md#backup).
- **Activity Logs**: every action — who, what, when and the result —
  searchable.

Docker and Backup Center are optional; App Center installs and removes
them.

## Web Apps

For administrators: put a website or web app online from a folder.

1. **New**, then choose the project's folder: in Home, in a shared folder, or
   anywhere on the server (with Server folders).
2. **Add and deploy**. RAST copies the folder, builds it and, once the app
   answers, serves it at `/app/<name>`.
3. After changing the project, **Deploy again**. The live app goes on until
   the new one works; when a build or a start fails, it simply stays.

RAST finds out how to build and start these by itself:

| Project | What RAST does |
| --- | --- |
| HTML pages | serves them as they are |
| Node.js (`package.json`) | installs with npm, pnpm or yarn, runs `build`, then `npm start`, or serves the pages the build made (`dist`, `build`, `out`) |
| PHP (`index.php`, `composer.json`) | `composer install`, then PHP's own server, on `public/` when there is one |
| Python (`requirements.txt`, `app.py`, `manage.py`) | a virtual environment, then FastAPI, Flask, Django or the file itself |
| Go (`go.mod`) | `go build`, then the program |
| Rust (`Cargo.toml`) | `cargo build --release`, then the program; Laravel for Rust with its `serve` command. The first build takes minutes, later ones compile what changed |
| Ruby (`Gemfile`) | `bundle install`, then Rails, or `rackup` for `config.ru` |
| Java (`pom.xml`, or `build.gradle` with `gradlew`) | Maven or the Gradle wrapper builds the jar, then `java -jar` with `-Dserver.port=$PORT` |
| .NET (`*.csproj`) | `dotnet publish`, then the app's dll |
| Deno (`deno.json`) | its `start` task, or `main.ts` |
| Bun (`bun.lock`) | `bun install`, `bun run build`, then `bun run start` |
| A `Dockerfile` | builds its image and runs it, whatever the language (see below) |

A server whose pages are built with Node.js (Laravel with Vite, for example)
gets its pages built first, then the server.

**Settings** has your own build and start command for everything else. An app
with a server listens on `0.0.0.0` and the port in `$PORT`. Node.js, PHP,
Python, Go and Rust come from App Center; Ruby, Java, .NET, Deno and Bun run
in their official Docker images, which the first deploy fetches. Apps with a
build or a server need Docker; plain pages need neither.

**A Dockerfile** goes before everything else: RAST builds its image (the
build log shows Docker's output) and runs it with the image's own command,
or the start command when there is one. The app answers on the one port its
`EXPOSE` names, or on `$PORT` when it names none or several. It runs as
RAST's service account, not root, so it cannot listen on ports below 1024 and
writes only to `/tmp` and `$DATA_DIR` (`/data`), which stays between deploys;
the paths kept between deploys are not used. Tests and the command before it
goes live run inside the image, with `sh`. To build such a project the usual
way, put `dockerfile = false` in its `rast.toml`; with **It is: Pages** the
Dockerfile is not used either.

- **Deployments**: every deploy with its build log. The live one and the one
  before it are kept, and **Roll back** switches in seconds.
- **Variables**: `NAME=value` lines as in a `.env` file, kept encrypted and
  given to the build and the app. Deploy again after a change.
- **Logs**: what the app prints.
- **Data**: files in `$DATA_DIR` (`/data`) stay between deploys; everything
  else in the app's folder is new with each one. **Delete** removes them too.
- **Database**: Settings → **A MySQL database** gives the app a database on
  your own MySQL server from App Center (install MySQL there first). The next
  deploy switches your MySQL on, makes a database named after the app
  (`web_<name>`) and a user that can use only it, and gives the app
  `DB_CONNECTION`, `DB_HOST`, `DB_PORT`, `DB_SOCKET`, `DB_DATABASE`,
  `DB_USERNAME`, `DB_PASSWORD` and `DATABASE_URL`; your own Variables with
  these names go first. The app reaches MySQL at the socket
  `/run/mysqld/mysqld.sock` (Laravel reads `DB_SOCKET`; elsewhere use the
  socket, not a host and port), never your home folder or root's password.
  The command before it goes live can run migrations. phpMyAdmin shows the
  database. Turning it off, or deleting the app, keeps the database: drop it
  in phpMyAdmin when you no longer need it.

### Apps from a Git repository

**New → From: A Git repository** takes the repository's address and branch
instead of a folder. Each deploy fetches the branch's newest commit, and
**Deployments** shows which commit each one was made from. RAST runs Git in a
container of the app, never on the server itself.

- A public repository needs only its `https://` address.
- A private one uses its SSH address (`git@github.com:you/app.git`) and the
  **deploy key** in **Settings → Source**: add it to the repository as a
  read-only deploy key (on GitHub: the repository's Settings → Deploy keys),
  then deploy. **New key** makes another one; the repository then needs the
  new key. Passwords and tokens in the address are refused.
- **Deploy new commits by themselves**: RAST looks at the branch every so
  many minutes and deploys a new commit, through the same checks as any
  deploy. A commit is deployed once, also when its deploy failed: push a fix,
  or deploy by hand.
- **Webhook**: to deploy right after a push, add a webhook to the repository
  with the address and secret in **Settings → Source**. On GitHub and Gitea:
  the repository's Settings → Webhooks, content type `application/json`,
  that secret, push events. On GitLab the secret goes in **Secret token**.
  A call that is not signed with the secret is refused; a push to another
  branch, or a ping, deploys nothing. The server has to be reachable from the
  internet for this, and **New secret** makes another one.
- **Previews of pull requests**: with **Deploy each pull request as a
  preview** on and the webhook's pull request events (GitLab: merge request
  events) on, each pull request to the app's branch is deployed through the
  same checks as an app of its own, `pr-<number>--<name>` (at
  `/app/pr-7--shop/` and under the base domain), with the app's settings,
  deploy key and Variables but not its domains or database. A new commit
  deploys it again; it goes when the pull request is closed or merged, or
  when previews are turned off. Pull requests from forks are never run. An
  app has 10 previews at most.

Submodules and Git LFS files are not fetched.

An app from a folder in Home or a shared folder can be deployed again by
itself when the folder changes: turn on **Settings → Source → Deploy when
the folder changes**. Once the app is deployed, RAST looks at the folder
every 15 seconds and deploys it after 20 seconds without changes, through
the same checks. `node_modules`, `vendor`, `.git` and the other folders a
deploy makes anew are left out.

### Checks before it goes live

Every deploy goes through the same stages, and **Deployments** shows the one
it is at, or the one it stopped at: copying the project, the build, the
tests, the start, and the check that the app answers. A deployment that fails
any of them never reaches visitors; the live one simply stays, and RAST's
notifications say where it stopped.

In **Settings → Checks before it goes live**:

- **Test command**, such as `npm test`, `php artisan test` or `pytest`, runs
  after the build in the build's container, without the app's data
  (`/data`). Its output follows the build's in the build log.
- **Health check path**, such as `/health`, has to answer 2xx or 3xx three
  times in a row. RAST asks it at `http://localhost:$PORT`, so an app that
  checks the host name has to allow `localhost`. Empty: any answer at `/`
  counts, a sign-in page or a 404 too.

A new server is watched for its first two minutes while the one before it
keeps running. When it stops answering three times in a row, RAST makes the
one before it live again by itself and tells you.

**Command before it goes live**, such as `php artisan migrate --force` or
`python manage.py migrate`, runs in the new deployment once it answers, with
the app's data. RAST first keeps a copy of `/data` (the newest two copies are
kept, in the app's `snapshots` folder), and a deployment whose command fails
does not go live. Only apps with a server can have one.

**It goes live**: **By itself** makes a deployment live once it passes the
checks. **When I press Promote** keeps it waiting at its staging address
while the live one goes on: open it from **Deployments → Open staging**,
then **Promote**. The command before it goes live runs at Promote, and the
new server is watched for its first minutes as with any deploy. A newer
deployment that passes the checks takes the waiting one's place.

### Data kept between deploys

Each deployment is a fresh copy of the project, so files the app writes there
(uploads, a SQLite database, logs) are gone after the next deploy. Paths in
**Settings → Data kept between deploys**, one per line, live in the app's
`/data` folder instead, and the deployment gets a link to them. The first
deploy moves what the project has there into `/data`; later deploys keep what
the app wrote and drop their own copy.

When the field is empty, RAST keeps what it knows each framework needs:
Laravel's `storage` and `database/database.sqlite`, and Django's
`db.sqlite3`. Paths are inside the project, such as `storage` or
`instance/app.db`.

### The project's rast.toml

A project can carry its settings in a `rast.toml` file in its own folder
(not RAST's own `rast.toml`), so they travel with the code:

```toml
build = "npm ci && npm run build"
start = "node server.js"
public_dir = "dist"          # for pages without a server
test = "npm test"
health = "/health"
before_live = "npx prisma migrate deploy"
persist = ["uploads", "data/app.db"]
dockerfile = false           # build it the usual way, though it has a Dockerfile
```

Every field is optional. What **Settings** says comes first, then
`rast.toml`, then what RAST finds by itself. A `rast.toml` with a field RAST
does not know, or a value it cannot use, stops the deploy and says why.

Each app runs in a container of its own as RAST's service account, without
access to other apps or the server's files, within the memory and cores of
Control Panel → Settings → App resources. It goes on when RAST restarts and
comes back when the server does.

Apps at `/app/<name>` share RAST's address, so RAST keeps cookies between
them and the browser out; an app with a sign-in of its own needs a domain of
its own. Only deploy projects you trust.

### Domains

**Domains** gives an app addresses of its own, from any provider (GoDaddy,
Hostinger, Rumahweb, Cloudflare and others).

1. Once per server, say how people reach it: a Cloudflare Tunnel, its public
   IP address, or a host name that leads to it. Then let the tunnel or proxy
   hand every name it has no rule for to RAST's address for apps,
   `http://127.0.0.1:8722` ([how](INSTALL.md#domains-for-web-apps)).
2. **Add domain**. RAST looks at the domain's DNS and shows what is left to
   do there, with the record to copy.
3. RAST keeps checking. **Live** means that the domain opens this app over
   HTTPS; visitors who come over HTTP are sent on to HTTPS.

With a Cloudflare Tunnel the domain's DNS has to be at Cloudflare, in the
tunnel's account: the domain stays registered where you bought it, and only
its nameservers change. On the free plan Cloudflare's certificate covers
`example.com` and `shop.example.com`, not `a.shop.example.com`.

**Base domain**, under **Connection of this server**, gives every app an
address of its own without adding domains one by one: with `apps.example.com`
the app `shop` answers at `shop.apps.example.com`, and a deployment that
waits for Promote at `shop--staging.apps.example.com`. It needs, once, a DNS
record `*.apps.example.com` that leads to this server, and certificates for
those names from the web server in front of RAST
([how](INSTALL.md#domains-for-web-apps)).

**Cloudflare**: for domains whose DNS is at Cloudflare, give RAST an API
token (Cloudflare: My Profile → API Tokens, with Zone → Read and DNS → Edit)
and it adds the records itself: **Add this record at Cloudflare** beside a
domain's record, and **Add \*.apps.example.com at Cloudflare** beside the
base domain. RAST keeps the token encrypted and never shows it again, and
only adds records: one that leads elsewhere stays, and RAST tells you.

A domain opens the app for everyone, so it answers while **Who can open it**
is **Everyone with the address**. Choose a domain unrelated to
RAST's own for an app you trust less.

## Control Panel

The Control Panel opens on **All settings**: every page you may open, as a
tile with one line on what it holds, by group. The sidebar has a search box
that also finds the tabs inside pages ("iptables", "2fa", "dns"), your
account card at the top (it opens **Profile**), **All settings**, and the
pages under these groups:

| Group | Pages |
| --- | --- |
| **Personal** | **Profile** (name, password, 2-factor sign-in, your browsers and apps that open windows as you) · **Appearance** |
| **Users & Files** | **Users & Groups** (for others: **My Groups**) · **Shared folders** · **Storage** |
| **Network & Security** | **Network** (read only) · **Security** |
| **Services** | **Mail** |
| **System** | **Components** · **Hardware** · **Alerts** · **Update** · **Settings** |

Accounts that are not administrators see only the pages they may open;
Network & Security, Hardware, Alerts, Update and Settings are for
administrators. In a narrow window the sidebar becomes a row of icons.

**Security** (administrators) has tabs for sign-in and session policy,
2-factor and lockout rules, the firewall (ufw), iptables, fail2ban, **Auto
Block** of addresses that keep guessing, SSL certificates and their expiry,
and CPU mitigations. fail2ban, ufw and CPU microcode install with one click.

**Alerts** (administrators) tells you when the server needs attention: a
disk filling up, CPU or memory staying high, or a Docker container that was
running and has stopped, keeps restarting or reports itself unhealthy. Every
administrator gets a notification; alerts can also go by email (through
RAST's Mail, so Mail needs a domain and, for outside addresses, sending set
up) and to a webhook such as a Slack, Mattermost or Discord incoming webhook.
Set the thresholds, how long a problem must last, containers to ignore and a
cooldown on the page, and use **Send a test alert** to check that messages
arrive. Each problem sends one message when it starts and, if you like, one
when it is over. Alerts are on from the start (notifications only), and they
carry on across restarts: a container that was running before a reboot and
did not come back is reported too.

**Update** (administrators) checks for new RAST releases every 6 hours and
updates with **Update now**; RAST restarts by itself and the desktop offers
**Reload**.

**Users & Groups** decides who may open which app and folder.
**Effective Access** explains, for one account, why it may or may not open
something.
