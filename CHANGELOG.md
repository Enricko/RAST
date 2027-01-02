# Changelog

All notable changes to RAST are documented here. The format is based on
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and this project
adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

Release notes published on GitHub are generated from the matching section of
this file by `scripts/changelog-section.sh`.

## [Unreleased]

### Added

- **App Center shows what you install** (`apps/packages/previews.ts`, `gallery.ts`):
  the page of every app, developer tool and server component has pictures of it
  at work, and a click shows them over the whole window; the arrow keys go to
  the next. Apps have a picture on their card, and so has the app on Home.
  Each page now has its actions at the top, the pictures, and beside them what
  it is with its version, size, license and source. Cards are wide enough for
  whole names. The pictures come with RAST; a package from GitHub shows its
  icon instead. See [docs/APP-CENTER-PICTURES.md](docs/APP-CENTER-PICTURES.md).
- **The app engine builds projects in any language** (host API 24;
  `worker/builder.rs`, `studio/images.rs`): an app package that runs web apps
  asks RAST what a project is and how it is built and started
  (`POST …/releases/{n}/plan`, by Railpack), builds an image, pages or tests
  from a Dockerfile it sends (`POST …/image`), and stops a build
  (`POST …/cancel`). RAST builds with a BuildKit of its own that leaves room
  for the apps, clears what it keeps by itself (at most 10 GB) and stops when
  nothing is built; Docker needs no `buildx` for it. An app that listens on
  another port than `$PORT` is found there, and one that listens on 127.0.0.1
  alone is told so. See [docs/APP-PACKAGES.md](docs/APP-PACKAGES.md).
- **An app can have more than one server** (host API 25; schema v56): background
  programs beside the server of a release, such as a queue worker, which start,
  stop and go back with it (`…/releases/{n}/programs`); pages from a folder of
  their own that go before the server (`run` with `pages`); and apps that only
  work in the background, such as a bot (`run` with `background`).
- **What an app needs runs beside it** (host API 26; `worker/webapps/services.rs`):
  an app package can give a web app a database or a cache of its own from a
  public image (`PUT …/apps/{id}/services/{name}`). It runs as RAST's account
  without capabilities in a network that only this app is in, its data stays
  through deployments, and it stops, starts and goes with the app. Copies of
  its data go into an account's files and come from there, and a window can
  open a console in it.

### Fixed

- **An app whose image keeps a folder apart leaves nothing behind**: each
  deployment of one with a `VOLUME` left a nameless Docker volume on the disk.
- **Overload protection no longer makes others wait for a slowed program**
  (`overload/engine/disk.rs`): a program that kept the disk busy was held by a
  limit on the disk. What it had written waits in the memory until the disk has
  it, and with that limit it waited there for minutes: Docker, which needs the
  disk in order for each container, took up to 107 seconds to make one. A
  program that writes now gets less of the processor instead, so it writes
  less, and the disk takes what is there at full speed. Making a container
  beside it takes less than half a second, once the disk has caught up.
- **"No limit" gives an app all cores again at once** (`worker/webapps.rs`):
  `docker update --cpus 0` changes nothing, so the old limit stayed until the
  app's next start.
- **What a script asks an app for gets no `<base>` of a page**
  (`studio/serve.rs`), below `/app/<name>/`.
- **Composer 2.11 installs again** (`packages/sandbox.rs`): App Center checks a
  tool in a sandbox where no program may make memory executable. PHP's regular
  expressions want such memory, and Composer 2.11 takes PHP's warning about it
  for an error, so its check failed with "Allocation of JIT memory failed". The
  checks now run PHP without that compiler. In Terminal and for your projects
  PHP works as before.
- RAST AI has its own icon in App Center's lists, as on the desktop.

### Planned

- Project-key release signatures (minisign/cosign) in addition to the keyless
  build-provenance attestations; the installer already supports fail-closed
  verification via `RAST_REQUIRE_SIGNATURE`.
- Provenance enforcement inside `rast update` (today: SHA-256 + version probe;
  attestations can be verified manually or with the installer).
- Automated restore drills and a documented JSON schema for backup manifests.
- Static musl builds are **not** planned for 0.1.x (see
  [docs/COMPATIBILITY.md](docs/COMPATIBILITY.md)).

## [0.16.1] - 2027-01-01

A small fix for pasting in Terminal on a phone. The database stays at schema 55.

### Fixed

- **The Paste button of Terminal on a phone** (`core/terminal-paste.ts`): RAST
  asked the browser for the clipboard twice, once for pictures and once for
  text, and an iPhone allows one answer for a tap, so text stayed out. Now it
  asks once. Where the browser keeps the clipboard closed, RAST says how to
  open it instead of naming keys a phone does not have.

## [0.16.0] - 2026-12-31

One desktop for several people and devices at once, live and the same on each;
overload protection, so that one program no longer takes the server down;
Security with an overview, ports, and domains for any program; a File Station
with tabs, several windows and Undo; and a command line for the AI programs
that work in VS Code. RAST is also much lighter, for the server and for the
browser. The database moves to schema 55.

### Highlights

- **Several people on one desktop, live**, as in Figma: pointers with names,
  windows that move while somebody drags them, and text as it is typed. Every
  screen of an account shows the same, one to one.
- **Overload protection** limits the one program that takes all memory, disk or
  processor, and everything else goes on as before.
- **Security** checks the server and leads to each fix, shows every open port
  with its program and who can reach it, and takes back a firewall change that
  locked you out.
- **Domains** for any program or container of the server.
- **File Station**: tabs, several windows side by side, Undo, color tags,
  Columns, Gallery and Quick look, and files dragged to your computer and into
  apps.
- **`rast` in VS Code's terminal** reads and does what RAST's apps do, for you
  and for AI programs such as Claude Code and Codex, which can also use the
  desktop while you watch. You allow what changes something.
- **Lighter**: a first visit loads 315 KB in place of 1.9 MB, and a server with
  nobody looking rests.
- **Ready for RAST Remote**, an app of RAST Pro that lets a colleague onto your
  desktop.

### Added

- **RAST has a command line in VS Code.** Type `rast` in its terminal: `rast files find
  invoice`, `rast docker logs web --tail 50`, `rast monitor now`. The AI programs that
  work there, such as Claude Code and Codex, can use it too, and read about an app only
  when they need it. What changes something waits on a card on your desktop until you
  allow it, once or for an hour; what reaches further (accounts, settings, security,
  software, deleting) is asked about every time, and sign-ins and shells stay closed.
  Apps from App Center can bring commands of their own ([docs/CLI.md](docs/CLI.md)).
- **An AI program can use your desktop, and you watch it.** With `rast desktop` it opens
  and closes apps, reads what a window shows, clicks, types and drags. You see its
  pointer by name, on every screen of yours, and Stop ends it. You allow it once or for
  an hour; deleting, sharing and settings are still asked about each time. Passwords,
  shells, other AI programs' chats and RAST's own questions stay out of its reach.
- **Somebody you invite can have the same access as you.** For an invitation of
  RAST Remote you can choose "Everything, the same as me": the person then sees
  your desktop as you do, with every app and setting, and on an administrator's
  desktop the whole server with Terminal. RAST asks for your password before the
  first one. Your password, your sign-in and RAST Remote itself stay yours, and
  taking it back in Control Panel → Profile signs them out at once (host API 23).
- **A visitor sees your desktop exactly as you have it:** the same windows at the
  same places and in the same size, the taskbar in the same order, on a screen of
  any size. It follows when you resize your browser.
- **Somebody can work on your real desktop from their own browser.** With RAST
  Remote, a person you give control is signed in to your desktop itself for the
  visit, so everything is as fast and as sharp as on your own second device. You
  see their pointer and what they do, and one click ends it. They reach
  your files, and your other apps (such as Mail, VS Code and RAST Code) when you
  allow it. Unless you give them the same access as you, nobody is an
  administrator while they visit: your password, other accounts, settings,
  Docker, backups and the server's own files stay closed, on an administrator's
  desktop also Terminal and RAST AI. A visit ends by itself when your page is
  gone for 90 seconds, and Activity Logs name the visitor.
- **Your desktop can stay open to people you chose, with your browser closed.**
  You allow RAST Remote to let them in once, with your password; a new password,
  or a click in Control Panel → Profile, takes it back and signs them out. A
  visit ends by itself when the visitor is gone for 10 minutes, and the list
  behind the circles has an **End** button for each visitor. Every account may
  open RAST Remote now (an administrator can still close it to some), and a link
  to nowhere shows a plain 404 (host API 22).
- **For makers of apps: a page for people without an account (host API 21).** An
  app may have one page that opens without a sign-in, for people somebody
  invited (`app.guests` in its manifest). It is off until an administrator allows
  it for that app, has no session and no part of RAST's API, and its connections
  have limits of their own, so that they never take the place of an account's.
  RAST Remote invites somebody to a desktop by a link this way.
- **For makers of apps: host API 20 and events for a visitor.** An app of RAST Pro
  asks `GET /v1/pro/license` whether a license opens it, and `dom.carryOut` in the
  window SDK carries out what a person at another screen does, so that the
  account's other devices follow. RAST Remote, a RAST Pro app that lets a
  colleague onto your desktop, is built on both.
- **Several people on one desktop, live.** Open your desktop on a second device,
  or let a colleague open it on theirs, and both work on the same screen at the
  same time, as in Figma. You see each other's pointers with their names,
  windows move while somebody drags them, and text appears as it is typed, in
  the fields of every app and in Notepad's documents, where everybody types in
  the same text and undo takes back your own words only. What a device typed
  while it was offline goes in when it is back. Circles in the taskbar show who
  is here; click them to follow somebody, say a few words beside your
  pointer or give yourself a name. The window you work in stays in front of you.
  A page that is alone has no connection for this, so it costs nothing then.
- **Every screen shows the same, one to one.** What you choose in a window is now
  the same on all your devices at once and is there again after a reload: icon
  sizes, sorting, filters, opened folders, selected items and previews in File
  Station, folded parts, tabs, ticked boxes, lists and dates in every app, and
  dialogs in Control Panel, Mail, App Center, Backup Center, Docker and Activity
  Logs. Choices that used to stay in one browser belong to your account now:
  pinned folders, Notepad's letters, Terminal's look, places of icons on the
  desktop, keyboard shortcuts and Do not disturb. Passwords, and the secret shown
  while you set up two-factor sign-in, stay on the screen they are on.
- **Dialogs of every app open on all your screens.** Apps from App Center need
  nothing for it: the click that opened a dialog on one device opens it on the
  others, as long as it sent nothing to the server, and closing it closes it
  everywhere. File dialogs show the same folder, view and choice, too. Tabs a
  button brings to the front follow as well, and so do buttons that stay
  pressed and panels a button opens.
- **Devices have their names.** The others see "Infinix X6833B", "Mac (M2)" or
  "Windows 11" instead of "Android phone" or "Mac". Browsers keep the name you
  gave your computer to themselves: type it once in the panel behind the circles
  in the taskbar, and that device keeps it.
- **WordCraft and PdfCraft on several screens.** What somebody writes in a
  document shows on the other screens a few seconds later, and everybody stays
  at their own place in it; a frame in their color says who is writing. When two
  write at the same moment nothing is written over: the second version is kept
  in a file of its own beside the document, and the window says where.
- **A shell in Terminal shows on every device at once**, and everybody may type
  in it: the tabs, their order and the shell in view are the same everywhere.
- **Overload protection.** One program that takes all memory, disk, processor or
  processes no longer takes the server down with it. RAST notices, limits that
  program alone and tells the administrators; everything else goes on as before.
  A test that leaks in Terminal is paused, and the terminal beside it stays as
  fast as ever; a disk copy runs slower while others wait for the disk. Control
  Panel → Overload protection shows what is limited, with **End**, **Restart**,
  **Let it go on** and **Never limit** on the row. It is on from the start and
  works through a small program of its own (`rast-overload.service`), so it acts
  when RAST itself would have to wait. Databases are never paused or ended.
- **Security has an Overview** that checks the server like a NAS's security
  advisor: administrators without 2-factor sign-in, the firewall, ports open to
  everyone, SSH, certificates, updates and backups. Every finding has a button
  that leads to its fix.
- **Ports**: every port in use with its program or container and who can reach
  it (only this server, your network, Tailscale or everyone), with **Open**,
  **Change** and **Close** on the row. **Open a port** starts from a service
  instead of numbers and addresses.
- **A firewall change can no longer lock you out.** RAST asks "Still
  connected?" after each one and puts the old rules back after a minute without
  an answer, also when RAST itself has stopped. This covers the rule list and
  the firewall's switch too. Closing SSH, or the port you came in by, asks first.
- **Ports that Docker opens** past the firewall are shown as open, and RAST can
  close them or limit them to your network and Tailscale, also after a restart.
- **Domains** for any program or container of the server, not only web apps:
  Control Panel → Security → Domains gives `notes.example.com` to what runs on
  a port. Each domain is for people with a RAST account, for your network and
  Tailscale, or for everyone. RAST shows where the way to it stops, and adds the
  DNS record at Cloudflare once it has a token. Domains stay open while RAST
  restarts. The database moves to schema 54.
- **File Station has tabs, in its title bar.** Each has its own Back and
  Forward, takes files dropped on it, and comes back with the window. The bar
  beside the tabs, and a window's only tab, move the window.
- **File Station in several windows.** One click in the title bar puts two of
  them side by side, and files are dragged from one to the other. A tab dragged
  out becomes a window; dragged onto another window's tabs, it goes there.
- **Files dragged out of RAST.** From File Station or the desktop to a folder of
  the computer, such as the Finder (Chrome and Edge): a file goes as it is,
  folders and several items as one zip. Where a browser extension stops these
  downloads ("Blocked by your organization"), RAST notices and from then on
  gets selected files ready first, up to 100 MB.
- **Files dragged into apps.** Every app that takes files of the computer takes
  RAST's files the same way, such as RAST AI's chat or a mail. WordCraft and
  PdfCraft open the documents dropped on them. Holding files over a window's
  button in the taskbar brings that window up.
- **Undo in File Station**: Ctrl+Z, or the button in the message, takes back
  renaming, moving, copying, deleting and new folders.
- **Quick access page**: a new window starts with your locations, pinned folders
  and the files you opened last.
- **Color tags** for files and folders, per account. They follow an item that is
  renamed, moved or restored.
- **Columns and Gallery**, two more views as on a Mac, and **Quick look**: Space
  shows the selected item large, the arrow keys go on. The database moves to
  schema 55.
- **Automatic security updates** (unattended-upgrades) install with one click.
- **Browser tests run in every account's terminals.** Terminal sandboxes, VS Code
  and RAST Code have what Chromium and Firefox need, with fonts and Xvfb, so
  Playwright and Puppeteer start them. `npx playwright install-deps` says that
  everything is there instead of asking for root's password. The first terminal
  after the update waits while RAST builds the new image (about 1.4 GB); an
  open VS Code or RAST Code gets it when it next starts.
- **Notepad has Open recent**: File → Open recent lists the text files you opened
  last, whichever app opened them; files opened or saved in Notepad join File
  Station's Recent files.
- **Resource Monitor shows what each program uses**: the page Programs lists
  services, containers, web apps and accounts with their processor, memory, disk
  and number of processes, busiest first, and marks what overload protection
  holds. It replaces a list of processes that only knew RAST's own.
- **Terminal finds text** (Ctrl+Shift+F, or Command+F on a Mac), names its tabs
  (double-click), marks a tab with new output or a bell, and brings Esc, Tab,
  Ctrl and the arrow keys to touch screens.
- **Undo in Mail**: archiving, deleting and marking as spam say so with an Undo
  beside it. Ctrl+Enter sends a message.
- **Larger previews in File Station**: pictures, videos, PDFs and text get the
  room of the window, and a click shows a picture in its real size where it was
  clicked; dragging moves it.
- **Quick search opens a page by its first letters** and what was typed, not
  what the mouse happened to lie on.

### Changed

- **Old versions of apps go by themselves.** App Center kept every version of
  every app: VS Code alone is 600 MB each. Now an app has the version in use and
  the one that was in use before it, for going back; RAST looks once a day. A
  server that has old versions already asks once: App Center → Installed shows
  how much they take, with **Remove**. Versions that somebody's program still
  runs in stay, and so do developer tools, of which several are used side by
  side.
- `rast update` keeps the two programs before the new one, where it kept all.
- **Activity Logs in plain words**: "Budi signed in" in place of
  `auth.login`, repeated actions in one line, filters for people, apps and
  problems, and older pages while you scroll. New actions appear without moving
  the line you read.
- **Backup Center starts with the answer**: whether your server is backed up,
  how old the last backup is and when the next one comes, with one button to
  turn automatic backups on.
- **Terminal reconnects for as long as it takes.** It says so after a few tries,
  with **Try now**, and comes back at once when the network does.
- **Docker tells a container that failed from one that was stopped**, and shows
  health checks.
- **App Center says when the catalog cannot be reached** in place of a warning
  about its signature, and tries again by itself.
- **On a phone** Control Panel lists its pages by name with a way back, Mail
  shows sender and subject on two lines, and Docker, Resource Monitor and App
  Center have their pages in one row.
- One notice for a finished background job instead of two.
- **RAST is lighter for the browser.** The first visit loads the desktop alone,
  413 KB of script instead of 1.4 MB; the apps follow in the background. RAST
  sends its files compressed: a first visit is 315 KB with its wallpaper,
  1.9 MB before in a local network.
- **Windows of App Center apps open sooner** where the connection is the limit.
  RAST keeps a compressed copy of their files, made once per version in the
  background: WordCraft's program is 40 MB on its way instead of 133 MB, and
  PdfCraft's 34 MB instead of 117 MB.
- **RAST is lighter for the server.** With nobody looking, RAST rests: it hears
  from Docker and from the kernel when something changes, in place of about 110
  small programs a minute that asked. The Resource Monitor reads processes and
  temperatures while a page is open.
- **Large folders and downloads** take about a tenth of the processor's time. A
  folder of 5000 files opens and refreshes at once.
- **Control Panel has a calmer look**: one surface for the sidebar, title and
  page, the path at the top (Security › Sign-in & Blocking › Auto Block), and a
  row per setting with its switch or box on the right. The search in the
  sidebar and in the start menu finds single settings, opens their page and
  lights up the row.
- Control Panel → Security has five tabs instead of eight: Overview, Ports &
  Firewall, Domains, Sign-in & Blocking and Advanced. Older links and
  search lead to the same pages.

### Fixed

- **A window you put partly off the desktop stays there on your other screens.**
  They moved it back to where all of it showed.
- **A window opened before the desktop had loaded is saved like any other.** On a
  slow line it stayed on that one screen, and was gone after a reload.
- **Signing out ends open connections at once.** A shell in Terminal, VS Code and
  RAST Code stayed connected for up to a minute after their session ended.
- **Restarting RAST is quicker with a graphics card.** The apps stop first when
  RAST restarts. While the graphics card's meter took its time to stop, RAST
  started them again and then waited three seconds for them.
- **A document open on two devices keeps what both wrote.** WordCraft and
  PdfCraft saved over what the other device had saved since: the last one to
  write won, without a word.
- **A document WordCraft or PdfCraft could not save is saved later.** While the
  connection was down the app took it as saved, so what was written then stayed
  in the window only. The window keeps it now, marks its title and saves it as
  soon as the server answers, also when another file is open by then.
- A second file opened in PdfCraft comes to the front. It stayed in a tab behind
  the first one, and opening one that was open already added a copy of it.
- A file you put into a WordCraft or PdfCraft document (a picture, some pages)
  leaves the window's title and place alone. The window took it for the open
  document.
- Two new files of one name, uploaded at the same moment: one is taken and the
  other one is refused. The second replaced the first.
- **Overload protection tells a slow sensor from a busy disk.** While an SSD
  takes a minute to say how warm it is, the kernel counts whoever asked as
  waiting for the disk, and the program that used the disk most was slowed for
  it. Waiting counts now only while the disk has something to do.
- **A slow temperature sensor or disk no longer holds RAST up.** RAST read them
  while every page load waited for the same lock. Some SSDs answer such a
  question only after a minute, several times a day, and a network folder whose
  server is gone may never do: RAST stood still for as long. Now they are read
  on the side; what is late shows its last value or is left out.
- **Closed windows end what they started.** Every Terminal that was closed went
  on asking the server every 10 seconds, Notepad kept a timer, and RAST Browser
  and RAST DB Studio their connections, until the page was loaded again.
- **Memory for sign-ins goes back.** Checking a password takes 19 MB for a
  moment, and RAST kept that for every one that was checked at the same time:
  200 MB after ten people. A flood of sign-ins now waits its turn as well.
- **A backup that was cut off no longer stops all later ones.** After a restart
  or a power cut during a backup, RAST said "another backup is already running"
  for good.
- **Uploads that were cut off give their space back.** What an upload had
  reserved stayed taken after a restart, up to a full quota with nothing in it.
  Unfinished files of uploads, copies, zips and backups are found and removed;
  they were hidden, so nobody could.
- **Connections of visitors who vanished end.** A laptop that was closed kept
  its connection to a web app, and VS Code running, without end.
- A page that asks an app which cannot start gets its answer at once after the
  first try. Each request waited 15 seconds, and six of them held up the whole
  desktop.
- `rast restore --from-s3` removes the downloaded backup also when the restore
  fails.
- **Backups you made stay until you delete them.** The clean-up of automatic
  backups also removed those made by hand, after 7 days or when there were more
  than 7, even with automatic backups turned off. It now removes only what the
  schedule made.
- **RAST warns about every disk that fills up.** Its own protection made all but
  its own folders look read-only, and RAST left read-only disks out of its
  warnings. Disks that are mounted in several places are listed once.
- Containers show their number of processes, which was always 0.
- Mail keeps its place in the list when a message arrives or gets a star.
- Activity Logs' export has the same filters as the page, and all of its
  columns.
- **One program that runs out of memory no longer closes every terminal.** When
  the kernel had to end a program in Terminal, systemd stopped the whole service
  with everybody's shells. Now that one program ends alone, also in RAST itself
  and in apps from App Center.
- **RAST restarts in seconds, every time.** A request left open, such as a
  paused download, an app that was slow to stop or a download of RAST's own in
  the background kept RAST waiting until systemd ended it after 30 seconds, with the desktop away meanwhile. Requests
  now get 3 seconds to finish and all apps together 3 more, and RAST no longer
  starts an app again while it stops itself.
- **RAST's log** no longer gets a warning for every subfolder of a deleted
  folder that was being watched.
- **A web app that stops right after its start** is reported with the line that
  names the error, such as "Cannot find module 'express'". RAST kept the last 15
  lines, which for Node.js are the end of its own stack.

### Security

- **The DKIM key library is up to date.** `mail-auth` 0.17 brings `rsa` 0.10,
  which closes the Marvin timing side channel (CVE-2023-49092,
  RUSTSEC-2023-0071). RAST signs outgoing mail with it in its queue, so the
  timing was not visible from outside; `cargo audit` no longer makes an
  exception for it. Existing DKIM keys keep working and sign the same.
- Incoming mail: DKIM signatures that leave out `From`, or that use SHA-1, no
  longer count as valid (RFC 6376 and RFC 8301).
- The copy of Playwright 1.55.0 (CVE-2025-59288) is gone from the repository.
  `tests/e2e/package.json` asks for 1.66.1 instead: `npm ci` there installs it.
  It is a development tool and was never part of RAST itself.

### Upgrade notes

- Update with Control Panel → Update or `sudo rast update`. The database moves
  from schema 53 to 55 at the first start; to go back to 0.15.x afterwards,
  restore the backup made before the update.
- Overload protection and the changes under Security work through RAST's root
  helper. Where Terminal is on, press **Restart helper** once in Control Panel →
  Update after the update, at a moment when open root shells may close: the
  helper runs the version before until then.
- The first terminal after the update waits while RAST builds the new image for
  terminals, VS Code and RAST Code (about 1.4 GB).
- App Center → Installed shows how much old versions of apps take and removes
  them after one click. From then on RAST does it by itself.
- For programs that use the API: every firewall change waits for
  `POST /api/security/guard/keep` and is taken back after a minute without it
  ([docs/API.md](docs/API.md)).

## [0.15.2] - 2026-12-25

A security fix for share links, with rules for them in Control Panel; a File
Station that replaces or keeps both, uploads whole folders, makes zips and
keeps every file when two have the same name; links that open in RAST
Browser; and far less work for a hard disk. The database stays as it is.

**Update soon if a group rule keeps accounts on your server away from File
Station.** From 0.13.0 to 0.15.1 such an account could still make public
links to its own files and to shared folders it may read.

### Highlights

- **Share links follow File Station's access rules**, and Control Panel →
  Share links lists every public link on the server, with rules for who may
  share, with a password or not, and for how long.
- **File Station**: replace or keep both, whole folders, **Compress to zip**,
  videos and music in the preview, and no file lost when two have the same
  name.
- **Control Panel** starts with what needs your attention, and its pages no
  longer mix.
- **Links open in RAST Browser** when it is installed, and so do Docker's
  ports, wherever you are.
- **Copying from Claude Code in a terminal works**, in Terminal and in VS
  Code.
- **A hard disk gets its rest**: the storage widget, the counts after a
  restart and the watch over folders no longer read whole homes again and
  again.
- **App templates**: 14 more for Docker's App catalog, and 13 web apps for
  RAST Deploy.

### Security

- **Share links follow File Station's access rules.** Making, listing and
  deleting share links (`/api/links`) now needs File Station, as the files
  themselves do: an account whose group policy denies File Station can no
  longer use them. A link also stops working (it answers 404) while its
  owner may not use File Station, and works again if access comes back.
  Reported privately by Ugur Celik ([@ucsurf](https://github.com/ucsurf)).
- **Every route of the API now has to say which app decides about it**: a test
  fails when one is added without. A new password on a share link ends what
  the one before had opened.

### Added

- **Share links in Control Panel.** A new page for administrators lists every
  public link on the server with its owner, how long it works and whether it
  does right now, to copy or stop it. Its **Rules** say who may share
  (everyone, administrators, nobody), whether a shared folder's files may only
  be shared by people who can change them, whether new links need a password
  and how long they last at most.
- **Share links where the files are.** The share dialog shows the links an
  item already has: copy them, change how long they work or their password,
  or stop them. Items you share carry a small link mark, and the lists follow
  every change by themselves.
- **Replace or keep both.** When a copied, moved or restored item meets one of
  the same name, File Station offers both. **Replace** puts what was there in
  the recycle bin and brings it back if the copy fails, and makes two folders
  of the same name one. Pasting into the same folder makes a copy
  (`onConflict` in the API).
- **Upload whole folders**, dropped on the window or with **Upload folder…**,
  several small files at a time. An answer to "this name is taken" can count
  for all of them, and there is **Keep both**.
- **Compress to zip** in the right-click menu makes the archive in the folder,
  as a job, within your quota (`POST /api/files/compress`).
- **Videos and music play in File Station's preview**, and the arrow keys go
  to the file before and after the one shown.
- **"Needs attention" on Control Panel's start page**: alerts that are on,
  disks and accounts almost full, certificates about to expire, parts of RAST
  with a problem and a new version, each a click from where it is dealt with.
  It shows only when there is something.
- **Shared folders in Control Panel** also name the groups that can open each
  one, and **Open** shows it in File Station.
- **Links open in RAST Browser.** With RAST Browser installed and its addresses
  chosen, a link to a website opens there, in a new tab of the window that is
  open: from RAST's own apps, from app packages, VS Code, mail messages, and
  WordCraft and PdfCraft. Without it, or where RAST is open at another address,
  links open in a new tab of your own browser as before. So they do with
  Ctrl, ⌘ or Shift held, and so do pages where you sign in or manage an
  account (Google, GitHub, a provider's keys): you are signed in there. An
  app package takes this part by naming `web` or
  `localhost` in `window.opens`
  ([docs/APP-PACKAGES.md](docs/APP-PACKAGES.md#links)).
- **Docker's ports open wherever you are.** For administrators with RAST
  Browser, the published ports in Docker lead to this server's localhost, also
  when RAST is open through a tunnel or a domain.
- **Addresses in terminals are links.** A web address printed in Terminal or in
  a container's terminal opens with a click. Pointing at a link says where it
  leads.
- **Docker app catalog templates.** Added 14 curated one-click templates to
  Docker's App catalog: 9Router, Open WebUI, n8n, Ollama, LiteLLM Proxy,
  Flowise, Vaultwarden, Ghost, PocketBase, Directus, Strapi, Umami, Plausible
  Analytics and Matomo (alongside WordPress and the existing templates), with
  single-host field prefill (`host`) and format-specific server secret
  generation (`hex64`, `base64-32`, `alphanumeric64`).
- **Web App Catalog for RAST Deploy (Host API 19).** Added 13 curated web-app
  templates compiled into RAST's app engine (`GET /v1/engine/catalog`,
  `GET /v1/engine/catalog/{id}`, and
  `POST /v1/engine/apps/{id}/releases/{n}/template`): 9Router, WordPress,
  Ghost, Matomo, n8n, Open WebUI, PocketBase, Vaultwarden, Flowise, Directus,
  Strapi, Uptime Kuma and Gitea. Each template unpacks a non-root `Dockerfile`
  with `/data` persistence, optional RAST-managed MySQL socket wiring, URL
  placeholder expansion (`{{BASE_URL}}`) and server-generated secrets, ready
  for the regular `image` → `run` → `live` deploy pipeline.
- **Web addresses of an app's own.** An app package can name one of its
  folders and up to four addresses for it (`app.site`,
  [docs/APP-PACKAGES.md](docs/APP-PACKAGES.md)). An administrator chooses the
  domain names in the app's window, and there RAST serves that folder's files
  and nothing else: no sign-in, no cookies, no API. A page there is apart from
  RAST's own, so an app can show what it does not trust. Only RAST's own page
  may show such an address in a frame. RAST Browser is the first to use it,
  for websites and for this server's localhost.
- **Apps with keys of their own.** An app marks its window's content with
  `data-keys="own"`: a key pressed there goes to the app first, and the desktop
  takes what the app leaves ([docs/APP-PACKAGES.md](docs/APP-PACKAGES.md#keys)).
- **RAST says that an answer is its own** (`x-rast: 1`), and tells app
  packages which ports it listens on (`ownPorts` in `/v1/info`), so that an
  app that opens this server's localhost keeps RAST out of it.
- **The server side of two apps of RAST Pro, RAST Code and RAST Circuit
  Studio.** Neither app is in App Center yet. RAST Code is a code editor made
  like VS Code; RAST runs its server program for each account in a sandbox of
  its own, and serves the pages of its extensions from closed-off addresses
  that open with a key ([docs/RAST-CODE.md](docs/RAST-CODE.md)). RAST Circuit
  Studio simulates circuits with microcontrollers, in containers without a
  network ([docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)). Both open with a
  RAST Pro license that includes them, and accounts other than administrators
  also need a rule that allows them.

### Fixed

- **Changes from outside show in every folder again, and RAST starts without
  reading through the disk.** RAST watched every folder of every home and
  shared folder: at each start it read through all of them, which takes minutes
  on a hard disk with development caches, and one folder it may not read ended
  the watch for all folders after it. On Linux it now watches the folders
  people look at (File Station, the desktop, Notepad, search results), from the
  moment they are shown.
- **No false "Docker is not answering".** RAST asked Docker for each container's
  size, which nothing reads. Docker refuses the whole list with sizes while one
  container is being removed, so apps that start and remove containers could
  raise the alert and leave the Docker app without its list for a moment.
- **A "?" typed into an editor that uses the browser's `EditContext`** (Monaco)
  stays in the text; it opened the desktop's list of shortcuts.
- **A menu closed right after it opened** leaves the keyboard where it was.
- **VS Code and the other programs that run for one account are left alone
  while they start.** Every minute RAST stops those nobody uses. On a slow disk
  a new container is there for seconds before it runs; a look at that moment
  took it for one that had ended and removed it, so the program started a
  second time under the person's hands. Right after a package was updated the
  same could happen to the container of the new version.
- **Copying from Claude Code in a terminal works.** Its full-screen view takes
  the mouse and copies a selection by itself when the button is let go, as
  tmux and vim do, with a terminal's copy sequence (OSC 52). VS Code in a
  browser only remembered such a copy itself, and RAST's Terminal left it
  out, so the computer's clipboard stayed as it was. Both put it on the
  clipboard now, when it comes soon after a key or a click; a program that
  asks for what is on the clipboard gets no answer.
- **The storage widget no longer keeps the disk busy.** "My Storage" on the
  desktop asks every minute, in every browser, and RAST read through the
  whole home folder each time to sort its files by type. With development
  caches (hundreds of thousands of files) on a hard disk that took most of
  the disk's time, and everything else on it waited. The count is kept now
  and made again when files changed, at most a small part of the time, and
  one at a time. The same goes for "Files on disk" in Control Panel →
  Storage, which also held up other requests while it counted.
- **After a restart, apps start and the storage counts finish.** On a hard
  disk the first count of a large home folder takes minutes. A browser gave
  up on it sooner, its result was lost while it went on reading, and every
  new request began another: some twenty at a time kept the disk busy, and
  RAST DB Studio stayed at "Connecting…". A count now goes on by itself, is
  kept, and is shared by everyone who asks. RAST DB Studio, VS Code, MySQL,
  the Android emulator and Terminal no longer wait for it, except for an
  account with a quota.
- **Catalog: one website that is down no longer holds up every update.**
  `rast catalog discover` stopped when a single website refused it (Adoptium,
  for Java, answers GitHub with "403" now and then), and App Center got
  nothing new until it answered again. That package now stays as it is and
  the others go ahead; the run shows a warning. The renewal of the catalog
  before it expires goes ahead too.
- **RAST DB Studio finishes its work before it stops.** RAST stopped an
  account's RAST DB Studio two minutes after its window was closed, and at
  once when the package was updated, also in the middle of a backup or a
  restore. It asks the program first now, and stops it when the work is done.
- **Web apps with a Dockerfile build on an installed server.** The Docker
  worker's service may only read the releases, and an image's build failed
  with "the release's build log is not ready" when the worker opened the log
  to write Docker's output. The worker now sends the output to RAST, which
  adds it to the log as it comes. Every app of the App Catalog is built from
  a Dockerfile.
- **File Station no longer loses a file when two have the same name.**
  Restoring two deleted versions of a file from the recycle bin, or copying
  files of the same name from different folders (search results) in one go,
  kept only one of them and said both were done. RAST now refuses and names
  the file, and a restore never replaces a file that is there.
- **Uploads go to the folder they were dropped in.** Files added while others
  were still uploading went to the first ones' folder. A failed upload stays
  in the list with its reason until you dismiss it (it disappeared after four
  seconds), **Cancel** works for waiting files and while File Station asks
  about a name, and a read-only folder or a size limit is named as such.
- **Unzip unpacks archives made by Python and similar tools.** Files stored
  with permissions but without a file type were left out, and the job said it
  finished with an empty folder. When links or special files are left out,
  File Station now says how many.
- **Long lists in File Station.** Delete, copy, move and restore take
  everything on a page of up to 500 items (more than 100 failed), folders come
  first and "file 2" before "file 10" across all pages, the folder tree shows
  every folder of a large one, and when the last page empties the page before
  it opens instead of "This folder is empty".
- **File Station says what went wrong.** A zip that can't be made and the
  public page of a share link give the reason instead of "error 400", a long
  copy or unzip is no longer called failed after 15 minutes while it runs, and
  the progress of one job no longer hides another's.
- **A mistyped current password no longer signs you out.** Changing the
  password, making new recovery codes and turning off two-step sign-in in
  Control Panel → Profile answered a wrong password as an ended session. The
  API answers 403 for it now, not 401.
- **Control Panel pages no longer mix.** Opening another page before one had
  loaded could show both, or the wrong one. Lists that other people change
  refresh in place without flickering, and a page whose refresh fails keeps
  what it shows (Storage) or offers **Retry** (Alerts).
- **Editing accounts, groups and shared folders in Control Panel.** An account
  that can't be saved says why, a quota you don't touch is not rounded to
  another size, a double-click opens one editor, saving no longer warns of a
  change "in another session" that was your own, a shared folder shows the
  right members on servers with more than 100 accounts, and a group folder
  with a space in its name can be edited.
- **Control Panel → Update** no longer says RAST is up to date when it has not
  checked, or could not.
- **A move between two disks keeps the copy it finished.** With homes and
  shared folders on different disks, a move copies and then deletes. When the
  delete failed halfway, RAST removed the finished copy as well, and what had
  been deleted was gone. The copy stays now and File Station says what could
  not be deleted; the recycle bin lists such an item too.
- **One notice for a finished copy**, move, zip or unzip, where three said the
  same.
- **Control Panel → Storage** shows a disk once when RAST's files and its own
  data are both on it, and notices line up with the page.
- **Installing from App Center, and saving in WordCraft and other web apps,
  waits for its turn.** When RAST wrote something else to its database in the
  same instant, either could fail with "database error".
- **A neighbour's cookie signs nobody out.** A page at another name under
  RAST's domain (a web app, RAST Browser) can set a session cookie for the
  whole domain, which browsers may send before RAST's own: of several, the one
  that signs in counts now.

### Upgrade notes

- Update with Control Panel → Update or `sudo rast update`. The database stays
  at schema v53; settings and services stay as they are.
- A share link whose owner may not use File Station answers 404 from now on.
  Control Panel → Share links shows every link and whether it works.
- For programs that use the API: a wrong current password answers 403 instead
  of 401. Restoring onto a name that is taken, or copying two items of the
  same name at once, answers 409 unless `onConflict` says what to do
  ([docs/API.md](docs/API.md)).

## [0.15.1] - 2026-12-18

Pictures and files pasted or dropped on a terminal of Terminal or VS Code are
typed as their paths, copy and paste work in full screen on a Mac, web apps
with a Dockerfile that takes long to build go live, and the package catalog
lists packages released long ago again. The database stays as it is.

### Highlights

- **Pictures and files in a terminal**, for Claude Code and every other
  program that reads a path.
- **⌘C and ⌘V in full screen on a Mac.**
- **A Dockerfile may take its time**: RAST waits up to 30 minutes for its
  image, as for a build.
- **App Center lists every package again**: PdfCraft had dropped out of the
  catalog.

### Added

- **Pictures and files in a terminal.** A copied picture pasted into a
  shell of Terminal or a terminal of VS Code, with the paste key or Ctrl+V,
  and files dropped on it from the computer, are uploaded to
  `.cache/rast-paste/` in the home folder and typed as their paths, the way
  a computer's own terminal types a dropped file's path; Claude Code shows
  such a path as the picture. Files dragged from File Station or the desktop
  are typed as the paths the shell finds them at (the server's own for
  administrators, `/home/<name>` in a sandbox and in VS Code), and dropped on
  VS Code's editor they open there. Ctrl+V with anything other than a
  picture on the clipboard stays the program's own key. `POST
  /api/terminal/paths` gives the Terminal those paths.

### Fixed

- **Copy and paste in full screen on a Mac.** Full screen locked every key
  for the desktop, and a Mac's browser runs ⌘C, ⌘V, ⌘X, ⌘A and ⌘Z from its
  Edit menu, which a locked key never reaches. Full screen now locks the keys
  of system and browser shortcuts (Alt+Tab, the Windows key, ⌘W, ⌘Q, Esc,
  F5 …) and leaves those five to the browser.

- **Catalog: packages released long ago stay listed.** `rast catalog
  discover` read only the 30 newest releases of a repository that releases
  several packages (`releaseRepos`), so a package whose last release was
  older dropped out of the catalog (PdfCraft, after the Android Emulator's
  0.2.1). It now reads every page, up to 1,000 releases.

- **Web apps with a Dockerfile that takes long to build.** RAST waited 90
  seconds for the image of a release's Dockerfile, its base image's download
  included, and failed the release with "the Docker helper did not answer in
  time" while the build went on. It now waits as long as a build may take
  (30 minutes).

### Upgrade notes

- Update with Control Panel → Update or `sudo rast update`. The database stays
  at schema v53.

## [0.15.0] - 2026-12-18

Web Apps becomes RAST Deploy, an app of RAST Pro, while RAST keeps the engine
that builds, runs and serves web apps, and web apps already online keep
running. Control Panel → Alerts gets tabs for RAST Pro's chat alerts, web apps
stay online while RAST itself restarts, and VS Code looks the same in every
browser of an account, runs Flutter from each person's own copy and reaches the
Android Emulator's phone for hot reload. Database schema v51 → v53.

### Highlights

- **Web apps with RAST Deploy**: deploying, settings, domains and databases
  move to RAST Deploy; RAST keeps the engine (host APIs 14 to 17), and web
  apps already online keep running.
- **Alerts in chats** with RAST Pro: Discord, Telegram, WhatsApp, Slack, Teams,
  Google Chat, email and webhooks, a live status card, uptime and history, in
  Control Panel → Alerts. RAST's own rules reach them through host API 18.
- **Web apps stay online while RAST restarts**, with the new `rast-domains`
  service.
- **VS Code**: the same in every browser of an account, Flutter from each
  person's own copy without a line in `~/.bashrc`, and hot reload on the
  Android Emulator's phone.
- **A command palette** on the desktop (`Ctrl+Shift+P`), and a click inside
  VS Code or any window that shows a page brings it forward.

### Added

- **Control Panel → Alerts: tabs for RAST Pro's chat alerts.** Alerts has a
  tab strip: **Rules**, RAST's own, and with RAST Pro **Channels** (Discord,
  Telegram, WhatsApp through Fonnte, the WhatsApp Cloud API, CallMeBot or
  WAHA, Slack, Microsoft Teams, Google Chat, email over SMTP and webhooks,
  each tested before saving), **Live status** (one Discord or Telegram
  message, drawn as a picture, that RAST Pro updates every 10 seconds to 5
  minutes and keeps at the bottom of the chat, one per chat), **Uptime** and
  **History**. The RAST Pro tabs open with a license that has alerts in it.

- **Host API 18: RAST's own alerts for app packages.** `GET /v1/alerts`
  gives a package's server the alerts Control Panel → Alerts has on now and
  the ones that started or ended since the last time it asked, so a package
  can pass them on (RAST Pro sends them to Discord, Telegram, WhatsApp and
  other chats). See docs/APP-PACKAGES.md.

- **Web apps stay online while RAST itself restarts or is stopped.** A new
  service, `rast-domains`, answers at the web apps' addresses and domains and
  keeps their MySQL sockets open whenever `rast serve` is down, and lets go
  when it is back. An app package may ask to outlive RAST too
  (`app.server.outlivesRast`), so RAST Pro's uptime watch tells a stopped
  RAST from a server that is off.

- **VS Code looks the same in every browser of an account.** Open editors,
  the layout, recent and trusted folders and what extensions keep in the
  window are kept with the account's VS Code settings in its home folder,
  not in each browser (code-server's remote storage, used when the
  installed code-server offers it). Each VS Code starts this way after its
  next restart; what a browser kept before stays in that browser.

- **Global Desktop Command Palette & custom keybindings.** Press
  `Ctrl+Shift+P`, `Alt+K`, `Ctrl+K` on the desktop, or click the taskbar search
  button to fuzzy-search open windows, launch apps, snap/arrange windows, toggle
  themes, or enter Full Screen with Windows Keyboard Lock. Press `?` to record
  custom shortcut bindings saved per browser.

- **Resource Monitor → Uptime & Alerts** shows this server's uptime, boot
  time and RAST's alert rules, and with RAST Pro its shutdown watch,
  heartbeat and incident history.

- **A server ID.** Each RAST server now has an ID of its own, such as
  `7KQ2M-X9D4R-0BWTF-6HN3C`, made at its first start and kept in its
  database: it stays the same through restarts and updates and comes back
  with a restore of the database. A license for an app package names the
  server it is for by this ID. Administrators find it in Control Panel →
  System health → Host resources, with a Copy button, and
  `sudo -u rast rast server-id` prints it.

- **Web apps for app packages (host API 14).** A package that asks for them
  (`server.webApps` in its manifest) and that an administrator allows, with
  the new **Web apps** switch in Control Panel → Hardware → Apps, can list the
  server's web apps, deploy one as **Deploy** does, follow the deploy, and read
  a fingerprint of an app's folder to know when it changed. It never sees an
  app's variables or database. A deploy it starts shows the package's name,
  and the activity log records it under the app's owner. `/v1/info` also
  gives packages the server ID
  ([docs/APP-PACKAGES.md](docs/APP-PACKAGES.md#host-api-v1)).

- **Private repositories and previews for app packages (host API 15).** With
  the same Web apps permission, a package can bring a web app's files from a
  repository RAST cannot fetch by itself (a private one it reads with a key of
  its own): each deploy waits for its files, unpacks them inside the app only
  and keeps the commit they come from. It can point an app from a folder at a
  repository, and back. It can also make previews of an app, such as one per
  pull request, at `/app/<app>-<key>/`, open to people signed in to RAST and
  without the app's variables unless it asks for them, and remove the previews
  it made. Deleting an app deletes its previews. The Web apps switch's text
  says that files a package hands over run with that app's variables and
  database.
  Database schema v51 → v52
  ([docs/APP-PACKAGES.md](docs/APP-PACKAGES.md#host-api-v1)).

- **An app engine for app packages (host API 16).** A package that asks for it
  (`server.engine` in its manifest) and that an administrator allows, with the
  new **Run web apps** switch in Control Panel → Hardware → Apps, can make and
  run web apps through RAST: it gives each release its files, has RAST build
  and start it in a container next to the live one, checks it, and puts it live
  at the app's address and domains, with a database when it asks for one. It
  can also take over a web app made with an earlier RAST, with its settings
  and variables; the app stays online when it changes hands, when the switch
  is turned off and when the package is uninstalled. The package may
  read the folders in administrators' Home and shared folders it makes apps
  of, as the switch's text says; Server folders stay with administrators.
  Database schema v52 → v53
  ([docs/APP-PACKAGES.md](docs/APP-PACKAGES.md#host-api-v1)).

- **What RAST knows of an engine app (host API 17).** A package that runs web
  apps through the engine also learns whether the live release is running, where
  RAST shows the live and the staged release, the app's name under the base
  domain, its live database, the variables RAST adds for it with the project's
  `.env` files, and what the app uses on disk. It can make the Cloudflare
  record of a domain the app has already, and read a release's small files
  alone to tell what a project is. See `docs/APP-PACKAGES.md`.

- **More ways to reach an engine app.** An app answers through a Cloudflare
  Tunnel, the server's public IP and a host name at once, with public access
  set for each address (its path, the base domain, custom domains). Domain
  checks fall back to DNS over HTTPS, each app may have CPU and memory limits
  for its container, and an app served under a path gets its root-absolute
  links rewritten to that path.

### Changed

- **Web Apps is RAST Deploy now, an app of RAST Pro.** The Web Apps window
  and its API leave RAST; RAST keeps the engine that builds, runs and serves
  web apps (host APIs 14 to 17), and RAST Deploy drives it, with deploys on
  every change of a folder or a repository, private repositories and
  previews. Web apps made with an earlier RAST keep running at their
  addresses and domains, with their databases, and RAST Deploy takes each one
  over with its settings and variables.

- **Control Panel → Alerts → Rules: no Webhook part.** Alerts go to every
  administrator's notifications and, when turned on, by email. Discord,
  Telegram, WhatsApp, Slack, Teams, Google Chat and webhooks are the
  Channels tab, with RAST Pro, so one alert reaches a chat once. A webhook
  saved by an earlier version stays unused.

### Fixed

- **`flutter run` from VS Code connects to the app on the Android
  Emulator's phone.** It installed and started the app, then kept saying
  "Connection refused" for the app's VM service, so hot reload and
  debugging stayed off: the phone's adb runs in the Android Emulator's
  container, where `adb forward` opened its ports. VS Code now listens on
  each port adb forwards too and takes it to the phone through adb's socket
  file in the home folder (a small relay on code-server's own Node, from
  VS Code's next start).

- **A click inside VS Code brings its window forward.** Windows that show a
  page in a frame (VS Code, phpMyAdmin, DB Studio, the Android Emulator,
  app web pages, mail messages, file previews) stayed behind another window
  when clicked inside, also when the click went from one such window
  straight into another. The desktop now follows which frame has the focus,
  and a window that comes forward without a click in it (from the same
  account's other browser, the taskbar's menu) takes the focus from a frame
  in another window, so keys go to the window in front and a click back in
  the frame brings its window forward again.

- **Flutter in VS Code runs without a line in `~/.bashrc`.** The Dart and
  Flutter extensions followed the `flutter` command to App Center's shared,
  read-only folder and put its `bin` first in every terminal, so `flutter
  run` stopped at "Read-only file system". VS Code now prepares each
  person's own copy of the SDK as it starts and keeps it first on PATH, also
  in the login shell VS Code takes its extensions' PATH from. Flutter
  installed before this version gets the new launcher when RAST starts.
- **A web app's build log keeps its beginning.** A build started the log over,
  so it no longer said which repository and commit the files came from. The
  build's output now follows it, under a line of its own.

- **A web app's build reaches only its own log** of its release's folder. A
  build or its tests could replace the folder of the app's files with a link
  to another folder on the server, which RAST then served as the app's pages
  at its address, or kept its paths through. Builds now get the release's
  `build.log` alone, which RAST readies before each build; RAST serves pages
  and keeps paths only from the folder it made, never through a link in its
  place. The Docker worker no longer makes files in a release's folder, so a
  Dockerfile's build also works with the worker's own user, as installed.

- **RAST stays inside a web app's folders while they change.** A deploy moves
  kept paths into the app's `/data`, copies `/data` before the last command
  and copies the project's folder, and others may write there meanwhile: the
  running app, a terminal or VS Code. A folder swapped for a link at that
  moment could lead RAST elsewhere, to put or replace a file outside the app
  or to take one in. RAST now works through folders it holds open, never
  through a link, and a copy that something changes meanwhile fails and says
  what changed.

- **Packaging a web app takes only its own pages**, also while they change: a
  public folder that is a link to another place is refused. The version given
  for it names the package's folder and is checked first; one such as
  `../../../webapps` emptied another folder of RAST's.

- File Station shows the names of files in a window of 900 to about 1,000
  pixels with the Details pane open: the list gives up its Type column first,
  then Date, where the names used to shrink to nothing.

- Notification Center keeps the notifications only: short pop-up messages
  stay out of it.

- App Center opens a package's page when it is asked to while its window is
  already open.

- App Center offers a newer catalog version as an update for runtimes that
  are installed for the whole server too.

### Upgrade notes

- Update with Control Panel → Update or `sudo rast update`. The database moves
  from schema v51 to v53 at the first start; to go back to 0.14.x afterwards,
  restore the backup made before the update.
- Web apps made with Web Apps keep running at their addresses and domains,
  with their databases, also after restarts. To deploy or change them,
  install **RAST Deploy** in App Center, open it with a RAST Pro license and
  press **Take over** on each app.
- `rast-domains`, which keeps web apps online while RAST restarts, comes with
  the installer. On a server installed before, run the installer once more:
  it upgrades in place, keeps `/etc/rast` and `/var/lib/rast`, and adds and
  starts the service. `rast update` replaces the program only.
- VS Code's changes reach each VS Code when it next starts. A VS Code with
  **Keep running** on goes on as it is until it is stopped once.
- RAST Pro 0.8.0 (alerts in chats) needs RAST 0.15.0 for host API 18.

## [0.14.2] - 2026-12-17

RAST DB Studio works for every account given the app: each one gets
databases of its own, kept apart from the server's. The database schema stays
at v51.

### Added

- **My databases in RAST DB Studio.** RAST runs RAST DB Studio (package
  `rast-db` 0.4.0 and later) for one account at a time, in its own container
  with the account's home folder, as it runs MySQL and phpMyAdmin for an
  account: `POST /api/dbstudio/start` and `/stop`, `GET /api/dbstudio/status`,
  and the account's own server below `/api/dbstudio/mine/`. Its connections,
  SQLite files and backups stay in the account's home folder, its MySQL from
  App Center is connected by itself, and only the account reaches it. An
  administrator gives the app in a group's (or one account's) application
  rules, and the window closes for an account the app is taken from. Accounts
  other than administrators' reach no network from it; This server's
  databases (`/api/db`) stay with administrators. See
  [docs/MYSQL.md](docs/MYSQL.md#rast-db-studio-for-each-account).

### Fixed

- An app from App Center given to someone who is signed in shows in their
  Start menu at once, and one taken away goes at once; before, it waited for
  the page to be loaded again.

## [0.14.1] - 2026-12-17

PostgreSQL joins App Center's Developer tools, built from postgresql.org's
own source, and each new official release arrives as an update. The database
schema stays at v51.

### Added

- **PostgreSQL in Developer tools.** App Center lists PostgreSQL with the
  other runtimes, in a new **Databases** group: its versions (19, 18, 17, 16)
  install side by side and their commands (`psql`, `pg_dump`, `pg_restore`,
  `initdb`, `pg_ctl`, `postgres`, …) work in terminals like any runtime's. A
  PostgreSQL the server already has from its package manager shows as the
  *System* version and keeps its own commands for services and root scripts.
  The official catalog builds PostgreSQL from postgresql.org's source, checks
  it against the SHA-256 postgresql.org publishes, and offers a newer official
  release as an update.
- **Runtimes their own repository releases.** The catalog tool (`rast
  catalog`) takes a runtime from a repository's `<id>-v<version>` releases,
  as it takes app packages: `packages.<id>.runtime` in `catalog.config.json`
  holds the manifests' runtime section (`{version}` and `{major}` filled in
  per version), `requires` what its artifacts need, and each version joins
  the channel whose id it starts with.

## [0.14.0] - 2026-12-15

Notepad arrives for text files, like Windows Notepad, and takes the place of
the Code Editor package. Web Apps has a new window and a terminal for each
app, and works with the server's own MySQL, which App Center now installs and
updates for the whole server, like PHP. Database schema v50 → v51.

### Highlights

- **Notepad**, built in: a double-click opens a text file in it, from
  settings and logs to code.
- **Web Apps** has a new window, with a page for each app, its `.env` in
  **Variables**, and a **Terminal** for migrations.
- **The server's own MySQL** in App Center, installed and updated like PHP,
  for web apps and phpMyAdmin too.
- **Domains** say where they stop on their way to the app, and RAST finds the
  server's Cloudflare Tunnel by itself.
- The **taskbar** fits phones, and **Users & Groups** lists every app.

### Added

- **A terminal for each web app.** An app's **Terminal** tab opens a shell in
  its live deployment, as the app runs there: in its folder, as RAST's service
  account, with its variables and its database. It is for what a deployment
  does not do by itself, such as a database migration: for Laravel, Laravel
  for Rust, Django and Rails the tab shows the command, puts it at the prompt,
  and can make it the **Last command** of each deployment. The session stays
  while another tab is open, and the tab offers one in a newer deployment once
  that is live. Only the container RAST made for the app opens one
  ([docs/USER-GUIDE.md](docs/USER-GUIDE.md#an-apps-terminal-and-its-migrations)).
- **Notepad**, a built-in app for text files, like Windows Notepad: tabs, the
  File, Edit and View menus, find and replace, go to line, zoom and word
  wrap, with the file's place, the caret, line endings and encoding in the
  status bar. It opens notes, settings, files without an extension (`hosts`,
  `Dockerfile`, `.env`), logs up to 4 MB and code; a file in Server folders is
  saved as root. A saved tab follows changes made elsewhere (a log stays at
  its end) and an edited one is told; unsaved text waits in the browser and
  comes back with the window. Whoever may open File Station may open Notepad
  ([docs/USER-GUIDE.md](docs/USER-GUIDE.md#notepad)).
- MySQL in App Center works like PHP: **Install** and **Update** are about the
  one MySQL of the whole server, for every account, website and service, root
  included. App Center finds the MySQL or MariaDB a server already runs and
  shows its version, port, whether it runs and the newer version apt has.
  **Update** first saves every database in `/var/backups/rast-mysql/`, lets
  the new version check the server's settings, then updates it with apt and
  checks that every database is there. The MySQL app, which gives an account a
  server of its own, has its own part on the page
  ([docs/MYSQL.md](docs/MYSQL.md#the-servers-own-mysql)).
- **Web Apps and phpMyAdmin work with the server's MySQL too**, not only with
  an account's own. An app's **Database** tab has the choice, and takes
  a database that is there already or makes a new one; the app gets a MySQL
  user that can use only that database. Each deployment keeps the database it
  was made with, so rolling back brings it back. Administrators' phpMyAdmin
  (package 5.2.3.1 or newer) switches between both servers in its window, and
  signs in to the server's without a password to type
  ([docs/MYSQL.md](docs/MYSQL.md#web-apps-and-phpmyadmin-on-either-mysql)).
  Database schema v50 → v51.
- **A web app's Variables show its `.env`.** Each variable of the project's
  file is there with its value; one changed on the page is kept by RAST and
  goes before the file, which stays as it is. The page also shows the other
  `.env` files, adds the names of `.env.example` the app does not have yet,
  fills in what visitors need where the file has settings for a developer's
  computer (`APP_DEBUG=true`, `APP_URL=http://localhost`), hides passwords and
  keys, and says when the `.env` changed after the last deployment. **New web
  app** does the same before the first one.
- **A domain says where it is on its way to the app**: its DNS at Cloudflare,
  the DNS record, the tunnel, HTTPS. The step it waits at names the reason and
  what to do, such as the nameservers to replace, the record to add or the rule
  of the tunnel that sends the name elsewhere.
- **RAST finds the Cloudflare Tunnel of the server by itself**, with its ID,
  whether it is connected and whether it hands names to RAST, so a domain can
  be connected without setting anything up first. It reads only the status page
  of `cloudflared` and changes nothing there. Web Apps offers names that are
  free for an app, connects `www` along with a domain, and with an API token
  makes the DNS record in the same press.

### Changed

- **A double-click on a text file opens it in Notepad**, in File Station as on
  Windows; **Preview** stays in the right-click menu and in the details pane.
  Notepad takes the place of the Code Editor package for single files, and
  VS Code for projects: Web Apps opens an app's folder in VS Code, and App
  Center's Home features VS Code, the Android emulator and RAST AI.
- **Web Apps has a new window.** The first page lists every app with its state,
  its address and the one thing to do next. An app has a page of its own with
  Overview, Deployments, Domains, Variables, Database, Logs and Settings;
  adding an app is a page that says what RAST found in the folder. Settings
  that are seldom changed stay folded, everything fits a phone, and changes
  that wait for a deployment show on every device.
- An app's **Variables** hold only what you put there: the database's, which
  RAST gives the app, are shown apart from them.
- A web app's variable may use another one, as in a `.env`:
  `MAIL_FROM_NAME=${APP_NAME}` gives the app the name. Pasted from a Laravel
  `.env`, such a line reached the app as it was written.
- phpMyAdmin goes on when an account switches its own MySQL off while
  phpMyAdmin is open on the server's.
- What apt installs, updates or removes shows in App Center within a minute
  (a runtime the server updated by itself, for one), instead of at the next
  catalog check. App Center's **Check for updates** also lets apt look.
- What App Center installed or updated shows as one notification.
- The taskbar fits phones, upright and on their side. Its controls are
  finger-sized and the tray keeps notifications, the clock and your account, so
  the apps get the room; the connection shows there only while it is down.
  **Connection status** and **Full screen** are in the account menu, next to
  the theme. Apps that do not fit scroll with a swipe (only the first five
  showed before, so an open window could have no button).
- On a wider screen that runs short of room, the taskbar drops the date and your
  name before the app names.
- The dialogs of **Users & Groups** have tabs, with a count of what is set on
  each, and Save stays in view. Each app's row says what it is for and whether
  it is open by default; choosing **Allow** for App Center, Terminal or the
  server's folders says what that hands over.
- **Users & Groups** on a phone shows each account's role and status and its
  menu, which were off the screen.

### Fixed

- The buttons and messages in the windows of **phpMyAdmin**, **MySQL** and
  **VS Code** can be read in the dark theme, also in the versions installed now.
- **Users & Groups** lists every app in a group's and an account's rules. Mail,
  Web Apps and the apps from App Center (VS Code, Browser, MySQL, WordCraft…)
  were missing, so no rule could be set for them there.
- A group or account with a rule for an app that was uninstalled can be saved
  again. The rule stays, shows as **Not installed**, and can be cleared.
- The account menu in the **Users** table is no longer outside the window at its
  usual size.
- The unread count no longer covers the bell in the taskbar.
- The account, connection and clock panels scroll on a short screen instead of
  running off its top.
- An account's MySQL that takes long to start the first time, on a slow disk,
  is said to be starting; it read "MySQL did not start" although it did. A web
  app's deployment waits for it.

### Security

- phpMyAdmin (package 5.2.3.1) runs nothing that is kept in a database. It
  took bookmarks from any open database that had phpMyAdmin's own tables, so a
  web app could write a query there that ran as `root` once its table was
  opened. Its saved queries, history and designer pages are off for that.
- A link or picture on another site, or on a web app's own domain, opens no
  page of phpMyAdmin.
- RAST follows no link in a home folder to an account's MySQL socket and
  password file.

### Upgrade notes

- Update with Control Panel → Update or `sudo rast update`. The database moves
  from schema v50 to v51 at the first start; to go back to 0.13.4 afterwards,
  restore the backup made before the update.
- Code Editor has left App Center: Notepad opens single files and VS Code
  opens projects. An installed Code Editor keeps working until an
  administrator uninstalls it in App Center.
- Update phpMyAdmin (5.2.3.1), RAST AI (1.22.1) and VS Code (4.150.0.6) in App
  Center after RAST. phpMyAdmin 5.2.3.1 brings the fix under Security and
  opens the server's MySQL; RAST AI and VS Code then open text files in
  Notepad. Updating VS Code closes the VS Code that is running, so let its
  work finish first.

## [0.13.4] - 2026-12-14

Web Apps deploys websites and web apps from a folder or a public Git
repository into containers of their own, with domains, checks and rollback.
MySQL and phpMyAdmin arrive in App Center, windows snap like on Windows, and
the desktop shows the files of your Desktop folder. Database schema v37 → v50.

### Highlights

- **Web Apps** takes the place of Sandbox Studio: deploy, roll back, promote,
  and open each app at a domain of its own.
- **MySQL and phpMyAdmin** for each account, and a database for each web app.
- **Snap layouts** and a **Desktop folder** on the desktop; **App Center**,
  **Applications** and **Terminal** have new layouts.
- **App resources**: one place for the memory and cores of every app.

### Added

- **Web Apps** (Sandbox Studio before): deploy websites and web apps from a
  folder in Home, a shared folder or Server folders. A deploy copies the
  folder, builds it (Node.js, PHP, Python, Go and Rust projects are
  recognised, with pages built by Node.js too, or set your own commands) and runs it in a container of its own at
  `/app/<name>`. The live app goes on until the new deployment answers, and
  **Roll back** brings back the one before. Each app has encrypted
  **Variables**, build and app **Logs**, a `/data` folder that stays between
  deploys, and WebSockets. Apps go on when RAST restarts and come back with
  the server.
- **MySQL and phpMyAdmin from App Center.** Two new App Center packages: each
  account's own MySQL server, which RAST runs in a container of the
  account's while it is switched on (its databases, socket and password in
  the home folder, no TCP port), and phpMyAdmin for it, served at
  `/phpmyadmin/` behind RAST's sign-in and signed in to that account's server.
  Like Terminal and VS Code, other accounts than administrators use them once
  an administrator allows them; App resources hold for both. See
  [MySQL and phpMyAdmin](docs/MYSQL.md).
- **Domains for web apps**, bought from any provider: Web Apps → Domains
  shows the DNS record each needs (and the nameservers to change when a
  Cloudflare Tunnel needs them), asks the domain's own nameservers where it
  leads, and shows **Live** once it opens the app over HTTPS. At its own
  domain an app keeps its cookies, so sign-ins work. They are served on a
  listener of their own, the new setting `apps_bind` (`127.0.0.1:8722`, or
  `"off"`), where nothing else of RAST answers.
- **Web apps from a public Git repository**: a web app can come from the
  branch of a public repository (its `https://` address) instead of a folder.
  Deploy fetches the newest commit, and each deployment shows which one it
  was made from. Git runs in a container of the app.
- **Promote, staging addresses and a base domain**: an app can wait for
  Promote: a deployment that passes its checks then waits at its staging
  address while the live one goes on, and the command before it goes live
  runs at Promote. A base domain (Web Apps → Domains) gives every app
  `<name>.<base>` and `<name>--staging.<base>` with one wildcard DNS record;
  Caddy's on-demand certificates ask RAST about these names too.
- **DNS records at Cloudflare**: with a Cloudflare API token, Web Apps →
  Domains adds a domain's record, or the base domain's wildcard, itself. It
  never changes a record that is there already.
- **A MySQL database for a web app**: Settings → A MySQL database makes one
  on the owner's MySQL server from App Center at the next deploy, with a user
  that may use only it, and gives the app `DB_*` and `DATABASE_URL`. The app
  reaches it through a socket of its own, so it never sees the owner's home
  folder or root's password; phpMyAdmin shows it.
- **Any language in a web app**: a project with a `Dockerfile` is built into
  its own image and run from it, on the port it exposes, as RAST's service
  account and without capabilities. Ruby (Rails, Rack), Java (Maven, Gradle),
  .NET, Deno and Bun projects are recognised and built in their official
  Docker images. `dockerfile = false` in `rast.toml` builds a project the
  usual way; old images go with their deployments.
- **Deploys when a folder changes**: a web app from a folder in Home or a
  shared folder can be deployed again by itself when the folder changes,
  through the same checks.
- **A web app's own rast.toml and the data it keeps**: a `rast.toml` in the
  project's folder can set its build, start, pages folder, tests, health
  check, a command before it goes live and the paths kept between deploys;
  Settings still come first. Paths kept between deploys live in `/data`, so a
  SQLite database or uploads are no longer lost on the next deploy, and
  Laravel's `storage` and SQLite file (Laravel for Rust too) and Django's
  `db.sqlite3` are kept without any setting. A command before it goes live (database migrations,
  for example) runs in the new deployment after a copy of `/data` is kept.
- **Checks before a web app goes live**: a deploy goes through stages (copy,
  build, tests, start, check) and Deployments shows the one it is at or
  stopped at. Settings → **Test command** runs the app's tests after the
  build, and **Health check path** has to answer 2xx or 3xx three times in a
  row before visitors get the new deployment. A new server is watched for
  its first two minutes with the one before it still running, and RAST goes
  back to that one by itself when the new one stops answering. A deploy that
  fails, or goes back, is told in RAST's notifications.
- **Snap layouts like Windows.** Drag a window to the left or right edge for
  half the screen, into a corner for a quarter, or to the top to maximize; a
  bar of layouts drops down near the top middle, and hovering a window's
  maximize button shows the same layouts (halves, thirds, quarters and more;
  rows on a portrait screen). After a window snaps, Snap Assist offers your
  other windows for the free places. Windows snapped together fill the whole
  screen: dragging the line between two of them resizes both, and when one
  is closed, maximized or dragged away, its neighbours grow over its place.
  Snapped windows stay snapped after a reload and on other devices (the
  desktop session gains the `snapped` state and a `snap` slot).
- **A Desktop folder in Home.** The desktop shows the files and folders of
  `/Desktop` in your Home (made for you the first time). Drag files between
  File Station and the desktop, onto a folder on the desktop, or around the
  desktop to arrange them; drop files from your computer to upload them.
  Double-click opens a folder in File Station and a file with its app or a
  preview; right-click has New folder, Paste, Upload files, Cut, Copy,
  Rename and Delete. Where each file sits is remembered per browser.
- **Apps are shortcuts in the Desktop folder.** The apps on the desktop
  become shortcut files in `/Desktop` (`Terminal.desktop`, a freedesktop.org
  desktop entry with an `X-RAST-App` key), once per account and in the
  places they had, so File Station shows the same things as the desktop.
  Shortcuts show the app's icon and open the app, on the desktop and in File
  Station; rename, move, copy or delete them like any file. Dragging an app
  out of Applications, or "Add to desktop", makes a new shortcut. The
  appearance settings gain `desktopShortcuts` (schema v39).
- **App resources** (Control Panel → Settings): choose the memory and cores of
  every app, for administrators and for everyone else. VS Code, the Android
  phone, MySQL, Terminal sandboxes and App Center apps' browser sessions get
  their account's choice; an App Center app's own server gets the larger of
  the two. More applies to what is running at once, less the next time it
  starts. The address is `/api/settings/app-resources`.

### Changed

- Projects in Sandbox Studio show up in Web Apps. They ran inside RAST and
  ended whenever it restarted; deploy each one once to bring it back. An edit
  in the project's folder is online after the next deploy, for plain pages
  too. Files whose name starts with a dot (`.env`, `.git`) are never served,
  except `.well-known`.
- Apps have no limit on memory or cores until an administrator chooses one in
  App resources, as on a desktop computer. This takes away the fixed limits
  they had: 4 GB or 2 GB and 2 cores for VS Code; 1 GB, 2 CPUs, 512 processes
  and a 512 MB `/tmp` for Terminal sandboxes; 5 GB, 6 cores, 2048 processes
  and a 512 MB `/tmp` for the Android phone; 1 GB and 256 tasks for App Center
  apps; 2 GB and 1024 or 512 tasks for browser sessions.
- The **Applications** window (the desktop's Applications icon) is laid out
  like App Center: a wide search, a sidebar with **All apps**, **On the
  taskbar**, **On the desktop** and the groups **Everyday**, **Developer
  tools**, **System** and **More apps**, and the apps as cards with their
  description or as large icons (the switch next to **Get more apps**). Each
  app has a … button with Open, the desktop shortcut, the taskbar pin and
  Show in App Center, and small marks show which apps are on the taskbar or
  the desktop. When no app matches a search, **Search App Center** looks
  there.
- VS Code has no limit on processes anymore, and its `/tmp` has the kernel's
  usual size: builds and coding agents in its terminals no longer stop VS
  Code's terminals and previews after a while. Its memory and cores stay as
  chosen in Control Panel. A VS Code started before this version keeps its
  process limit until its window is closed and opened again.
- VS Code runs as long as its window is open on the desktop, also when the
  browser tab is closed or you signed out, and stops 2 minutes after the
  window is closed (no more stop after 30 minutes without a window).
- App Center looks like an app store: one search over everything, a sidebar
  with **Home**, **Apps**, **Developer tools**, **Server**, **Installed** and
  **Updates**, cards with icons and a short description, a featured app on
  Home, Developer tools grouped into languages and build tools, and package
  pages with a facts strip (version, size, category, developer, licence).
  **Updates** has **Update all** and lists releases the catalog has not
  verified yet apart, and the Home page links to the Docker app's catalog of
  one-click apps.
- Terminal has a tidier window: tabs with a **+** button (or double-click the
  empty tab bar), a toolbar with **Paste**, **Copy** and **Ask AI**, and a
  status bar with the shell's state, the screen size and the text size. The
  new **Settings** button (gear) sets the text size, light or dark colours
  (or follow the desktop), the cursor shape and copy on select; they are kept
  per browser. Right-click the screen for Copy, Paste, Select all, Clear
  screen and more, and Ctrl+= / Ctrl+- / Ctrl+0 change the text size.
- A RAST app in Docker opens as its own page in the window, like a
  container, instead of a dialog: Overview (status, CPU, memory, containers,
  ports, storage and settings), **Logs** with search, pause and download,
  and **History** of its deployments. Its buttons follow its state (Start
  when stopped, Stop and Restart when running, "Working…" while busy), and
  the page comes back after a reload. Docker's sidebar marks the current view
  like App Center's.

### Fixed

- Ctrl+Shift+V now pastes into Terminal, and Ctrl+Shift+C copies the
  selection without opening the browser's developer tools.
- Terminal no longer checks the server twice as often after reconnecting.
- A RAST app's page in Docker shows its memory, CPU and settings as soon as
  it opens (before, they showed only after the app next changed).
- App Center no longer jumps back to the top of the list every minute or
  when a package changes.
- App Center keeps showing the progress of a server component's install
  (Docker Engine, LibreOffice) after it refreshes, and no longer reloads
  everything on each progress step of a package that is not on screen.
- The Updates count in App Center counts only updates that can be installed,
  not newer releases the catalog has not verified yet.
- Server components in App Center have their own icons (Docker's whale, a
  shield for the firewall, a chip for microcode) instead of one document icon.
- VS Code's connections are no longer cut while RAST cannot tell for a moment
  whether the account may use VS Code.
- VS Code's layout, trusted folders, disabled extensions, profiles and recent
  folders, which VS Code keeps in the browser, are saved for the account and
  come back after signing out and in, in another browser or on another
  device (needs the code-server package's window that saves them). Database
  change: `code_browser_state` (schema v38).
- **Flutter, Java, Kotlin, Gradle and Maven install from App Center again.**
  RAST checks a runtime after downloading it, and that check stopped Java and
  Flutter for a limit of RAST's own service (it may not run programs that
  compile code as they run). For official packages, whose files match the
  signed catalog, that stop is now recognised and the install goes on. Any
  other failure still refuses the install.
- **Flutter installs on servers with an `/etc/gitconfig`** (Git LFS creates
  one): the check leaves the server's git settings out.

### Upgrade notes

- Update with Control Panel → Update or `sudo rast update`. The database moves
  from schema v37 to v50 at the first start. RAST 0.13.3 cannot open it
  afterwards: to go back, restore the backup made before the update.
- Projects in Sandbox Studio are in Web Apps after the update, with their
  files. Deploy each one once to bring it online. Web Apps needs Docker (App
  Center → Docker).
- For web apps' own domains, send them to the new listener `apps_bind`
  (`127.0.0.1:8722` by default), from your reverse proxy or your Cloudflare
  Tunnel's catch-all rule. RAST's own address stays as it is.
- A web app that is open to everyone can be opened by anyone who knows its
  address. Give it production settings in **Variables** first, for example
  `APP_DEBUG=false` for Laravel.
- MySQL and phpMyAdmin from App Center need this version.

## [0.13.3] - 2026-12-12

VS Code shows your shared folders beside your home folder. No database change
(schema v37).

### Added

- **Shared folders in VS Code.** VS Code shows your home folder and the shared
  folders you may use side by side (at `/shared/<name>`, as in RAST), so files
  can be copied between them, also in its terminals. The access is File
  Station's: a folder you may only read is read-only there too. Losing access
  to one stops VS Code within a minute. Needs VS Code 4.150.0.4 or later from
  App Center to show them.

### Upgrade notes

- Update with Control Panel → Update or `sudo rast update`, then VS Code in
  App Center. VS Code windows that are open keep running through the RAST
  update; updating VS Code closes the one that runs, so let its work finish
  first.
- The programs in VS Code's terminals and its extensions can read the shared
  folders the person may read, and change the ones they may write in.
- VS Code asks once whether you trust the new workspace (Restricted Mode):
  its extensions start after you do.

## [0.13.2] - 2026-12-12

Every app now chooses files and folders in File Station, in a window over the
app, as on Windows. No database change (schema v37).

### Highlights

- **One file dialog for every app**: File Station itself, with its folder
  tree, address bar, search and New folder, to open files, choose a folder or
  save under a name.
- **Attachments and wallpapers from your RAST files**, as well as from the
  computer you are using.

### Changed

- Choosing a file or a folder works like on Windows in every app: File
  Station opens in a window over the app, with its folder tree, address bar,
  search, views and New folder. The dialog can be moved and resized, names
  can be typed, and it starts where the app last chose something. Copy to and
  Move to in File Station, Open and Save as in the Craft apps, the project
  folder in Sandbox Studio, attachments in Mail and the wallpaper use it.
- Mail attachments and wallpapers can come from RAST files as well as from
  the computer you are using (**From this computer**).
- Window SDK: `ui.pickFiles` opens the new dialog; `ui.pickFolder`,
  `ui.pickSave` and `ui.pickUploads` are new.

### Upgrade notes

- Update with Control Panel → Update or `sudo rast update`. VS Code windows
  that are open keep running through the update.
- VS Code, Code Editor and RAST AI use the dialog from their next versions:
  update them in App Center after RAST. Updating VS Code closes the VS Code
  that is running, so let its work finish first.

## [0.13.1] - 2026-12-12

File Station now works like Windows File Explorer, VS Code can keep a long job
running with the computer closed, and RAST supports the Android Emulator
package. No database change (schema v37).

### Highlights

- **File Station like Windows File Explorer**: address bar, folder tree, cut,
  copy and paste, drag and drop, icon views and a details pane.
- **VS Code: Keep running**, so a build or a coding agent finishes on the
  server, and VS Code opens where you left it.
- **Android Emulator support**: an Android phone in a window for each
  administrator (App Center → Android Emulator; needs Docker and KVM on an
  x86-64 server).

### Added

- **Support for the Android Emulator package**: an Android phone in a window
  for each administrator, run in a container with `/dev/kvm`. VS Code's
  terminals reach it with `adb`, and RAST AI can work in its window. See
  [docs/ANDROID.md](docs/ANDROID.md).
- **VS Code: Keep running.** Administrators have a switch in VS Code's title
  bar that keeps their code-server, and what runs in its terminals, going
  while the window, the browser or the computer is closed, so a long build or
  coding agent finishes on the server. Off by default: without it VS Code
  stops 30 minutes after its last window closes, as before. New endpoint
  `POST /api/code/keep`; see [docs/VSCODE.md](docs/VSCODE.md#keep-running).

### Changed

- **File Station looks and works like Windows File Explorer**: Back, Forward
  and Up with an address bar you can type in, a command bar, a navigation
  pane with Quick access pins and a folder tree, Details, List and icon views
  with thumbnails, a details pane with previews, a status bar, cut, copy and
  paste between folders and shared folders, drag and drop onto folders and
  the tree, rename in place, box selection, Properties and Explorer's
  keyboard shortcuts. Access to files and shared folders is unchanged; see
  [docs/USER-GUIDE.md](docs/USER-GUIDE.md#file-station).
- **VS Code comes back to the folder last open in it**, also when that folder
  was opened inside VS Code, after a reload, the next sign-in or on another
  device. A computer that slept for more than 3 hours reconnects too.
- An administrator's VS Code has 4 GB of memory (was 2 GB), and programs in
  `~/.local/bin` are on `PATH` in VS Code's terminals.

### Fixed

- Restarting or updating RAST no longer ends every running VS Code: right
  after its start RAST did not know its installed apps yet and took VS Code
  for removed. A moment when the database does not answer no longer ends one
  either.
- A running VS Code is no longer started again when a runtime was installed or
  RAST was updated, which ended what ran in its terminals; the change applies
  when it next starts.

### Upgrade notes

- Update with Control Panel → Update or `sudo rast update`. VS Code windows
  that are open keep running through the update.
- The Android Emulator downloads Google's Android SDK (about 1.1 GB) after you
  accept Google's licence in its window.

## [0.13.0] - 2026-12-12

Visual Studio Code now runs in a RAST window, App Center can install Docker
itself, and Docker gains a catalog of ready-made apps. Resource Monitor keeps
30 days of history, RAST sends alerts about the server, File Station makes zip
downloads and expiring share links, and the taskbar, Start menu and Control
Panel have new layouts. Database schema v34 → v37.

### Highlights

- **VS Code** for each account in a sandbox of its own (App Center →
  VS Code; needs Docker).
- **Docker in one click**: App Center installs Docker Engine and Compose, and
  an App catalog sets up Nextcloud, Jellyfin, Gitea and seven more.
- **Resource Monitor** with a page per resource and 30 days of history.
- **Server alerts** for disks, CPU, memory and containers, by notification,
  email or webhook.
- **File Station**: zip downloads, Unzip here and share links that expire.
- **A Windows-style desktop**: a taskbar you can reorder and move to any edge,
  a new Start menu that also finds settings and files, and widgets from every
  app.

### Added

- **App Center installs Docker itself.** On a server without Docker, the
  new Docker Engine server component (also on the Docker app's App Center
  page, behind Install on the Docker app, and on the Docker app's
  "not available" notice) adds Docker Engine with the Compose v2 plugin,
  creates and starts `rast-worker.service` and turns `docker_enabled` on, so
  the Docker app works without manual steps. It uses Ubuntu's `docker.io`
  and `docker-compose-v2` where Ubuntu has them, and Docker's own signed
  repository on Debian, Fedora and the RHEL family (openSUSE and Arch: their
  own packages). Docker that is already installed is kept. Administrators
  only, through the root terminal helper; the web server still never touches
  the Docker socket. RAST restarts once afterwards when the Docker app was
  off.

- **Docker app catalog: install apps in one step.** Docker has a new App
  catalog page with Nextcloud, Jellyfin, WordPress, Gitea, Uptime Kuma,
  Syncthing, Navidrome, Paperless-ngx, Grafana and Stirling PDF. Each card
  opens a short form (a free port is already picked, an admin password is
  suggested and can be copied); Install downloads the images with their own
  progress, generates database passwords and signing keys, keeps them
  encrypted, and starts the app as a normal RAST app. New endpoints
  `GET /api/apps/catalog` and `POST /api/apps/catalog/{id}/install`.
  Templates live in `src/docker/catalog/templates/` and pass the same Compose
  sandbox checks as any other app.

- **The taskbar works like Windows.** Drag taskbar buttons to change their
  order (or press and hold on a touch screen, or use Alt+Arrow keys); pinned
  apps keep the new order in your account. The taskbar can also sit on the
  top, left or right edge of the screen: right-click the taskbar or use
  Control Panel → Appearance. Windows, the Start menu, desktop icons and
  widgets make room for it. Adds migration 0037 (`taskbar_position`).
- **Appearance saves automatically.** Control Panel → Appearance and the
  Personalize dialog no longer have Save, Discard, Apply or Cancel buttons:
  every change shows at once and is saved a moment later, with a status line
  and "Try again" if a save fails.

- **Every app brings its own desktop widgets, as on a phone.** File
  Station (My Storage), Mail (Inbox), Docker (Containers) and Backup Center
  (Backups) now have widgets next to Resource Monitor's four. Installing
  Docker or Backup Center in App Center puts its widget on every desktop,
  and uninstalling an app takes its widgets away. The Widgets gallery lists
  widgets by app, each card shows its app's icon and an Open button, and a
  desktop holds up to 12 widgets (was 4). Widgets of apps an account may not
  open stay hidden and come back with the app. No database migration: the
  layout keeps its saved format and old widget ids.
- **App Center packages can offer widgets.** A package lists them in
  `app.window.widgets` (name, title, description, `addOnInstall`) and mounts
  them from its window module (`widgets[name].mount(ctx, sdk)`);
  `addOnInstall` widgets appear on every desktop when the package is first
  installed. See docs/APP-PACKAGES.md.
- **Automatic deployment of `main`.** A new **Deploy** workflow installs the
  build that CI made for each merge to `main` on your own server, through a
  self-hosted GitHub runner, after CI passes. A root-owned
  `rast-deploy` command backs up the database first, swaps the binary,
  restarts RAST, checks `/healthz` and puts the previous binary back when the
  new one does not answer. Setup: [docs/DEPLOY.md](docs/DEPLOY.md).
- **More checks in CI.** `cargo deny` (licence allow-list, crates.io only,
  no wildcard versions; `deny.toml`), `npm audit`, actionlint for the
  workflows, CodeQL for Rust, TypeScript and the workflows, dependency review
  on pull requests, and weekly grouped Dependabot updates. The pipeline is
  described in [docs/DEPLOY.md](docs/DEPLOY.md#the-pipeline).
- **A more detailed Resource Monitor with a new layout.** A page list on the
  left (Overview, CPU, Memory, Storage, Network, Processes, Containers, GPUs,
  Health) replaces the single long page. The Overview shows CPU, memory and
  the main volume as ring gauges, network speed, a list of anything near a
  limit, and four charts. Charts have a period switch (**1 hour**, **24
  hours**, **7 days**, **30 days**), a scale with units, times along the
  bottom and a tooltip with the exact values.
  - **CPU**: use of each core, model, physical and logical cores, clock
    speed, load, and temperature sensors (with their critical point) where
    the hardware reports them. Saved periods also show the peak, not only the
    average.
  - **Memory**: a bar split into used by programs, cache and buffers, and
    free, plus available memory, page cache, shared memory, memory waiting to
    be written, and swap.
  - **Storage**: every volume with its device, file system, free space and a
    read-only mark, and read and write speed, busy time and totals for each
    disk device.
  - **Network**: download and upload, totals and errors for each interface
    (loopback and container veth links are left out); administrators also see
    each interface's addresses.
  - **Processes** (administrators only): the busiest processes by CPU and by
    memory, sortable, with PID and user.
  - **Containers**: CPU, memory against its limit, and process count.
- **30 days of saved monitor history.** RAST now keeps CPU (average and
  peak), memory, swap, network and disk activity in the database: per minute
  for 26 hours, per 15 minutes for 8 days and per hour for 32 days, so the
  charts survive a restart. New migration `0036_monitor_history.sql` adds the
  `monitor_history` table; old rows are pruned every hour.
  - `GET /api/monitor/history` takes `range=1h|24h|7d|30d` (the default is
    the live hour as before) and a new `metric=io` for disk activity; the
    snapshot gains `cpuPerCore`, `cpuModel`, `cpuMhz`, `physicalCores`,
    `memory`, `processCount`, `os`, `diskIo`, `network.interfaces`,
    `temperatures` and `processes`. Other accounts get `processes: []` with
    `processesRestricted: true` and no interface addresses.

- **Server alerts** (Control Panel → Alerts, administrators). RAST watches
  disks, CPU, memory and Docker containers and tells every administrator when
  a disk fills up (90 % by default), CPU or memory stays above 90 % for 5
  minutes, or a container that was running stops, keeps restarting or turns
  unhealthy. Each threshold, how long it must last, which containers to leave
  alone and a cooldown are set on the page; alerts are checked every 30
  seconds. Each alert sends one message when it starts and, optionally, one
  when it ends. Besides the notification bell, alerts can go by **email**
  through RAST's own Mail (from the address of the administrator who saved the
  settings) and to a **webhook** (JSON that Slack, Mattermost and Discord show
  as a message). **Send a test alert** tries both. New routes `GET`/`PUT
  /api/alerts` and `POST /api/alerts/test`, a new realtime event
  `alerts.changed`, and audit actions `alerts.update`, `alerts.test` and
  `alerts.email`. The settings live in the settings table, so there is no
  schema change.
  - Alerts are **on by default** after the upgrade, with in-app notifications
    only (email and the webhook stay off until set up).
  - What the alerts know is saved too: a restart or an update does not send
    an alert again, and a container that was running before a reboot and did
    not come back still alerts. Docker itself not answering for the
    container rule's minutes is an alert of its own.
  - A webhook gets one post per check with every alert in it, tried again
    after 2 and 5 seconds when it cannot be reached or answers with a server
    error.
  - Alert emails keep a copy in the sending administrator's Sent folder (it
    counts toward their storage) and are logged as `alerts.email`, not as mail
    they sent. A full data disk can stop the email; the notification still
    shows.
  - **Send a test alert** works once every 10 seconds, and only while alerts
    are on.

- The start menu's search finds Control Panel pages and their tabs and files
  and folders in your Home, as well as apps, grouped under Applications,
  Settings and Files. Up and down move through every result; administrator
  pages stay out of other accounts' results, and files only show for accounts
  that may open File Station. A found file opens File Station at its folder,
  filtered to its name, with the file selected. Files are searched from three
  characters, once typing pauses; tabs only administrators see stay out of
  other accounts' results.

- **File Station: zip downloads.** Download a folder, or several selected
  items, as one zip that streams while it is made
  (`GET /api/files/archive`). Links, devices and temporary upload files are
  left out.
- **File Station: Unzip here** for `.zip`, `.tar`, `.tar.gz`/`.tgz` and
  `.tar.xz`/`.txz` files, as a background job (`POST /api/files/extract`).
  Names that escape the folder fail the job, links and devices are skipped,
  and quota applies.
- **Share links that expire.** Share a file or folder with anyone through
  a `/s/<token>` address, for 1 hour to 90 days, with an optional password;
  see, count and stop your links from File Station (administrators: every
  account's). Links read as their owner and stop when the item moves or the
  owner loses access. New API: `/api/links` and `/api/public/links/{token}`.
  Database schema v34 → v35 (`share_links`).

- **VS Code in a window (App Center → VS Code).** The new `code-server`
  package from the official catalog runs
  [code-server](https://github.com/coder/code-server), Visual Studio Code in
  the browser, for each person in a sandbox container like Terminal's (their
  home folder only, no root, read-only system, limits), on a Unix socket,
  signed in with their RAST session: RAST serves it at `/code/` and never
  passes its own cookies on. Administrators' code-servers can install
  extensions from Open VSX; others have no network and are allowed per
  person like Terminal (denied by default). A new code-server release shows
  up in App Center as an update. Needs Docker. New endpoints
  `GET /api/code/status`, `POST /api/code/start` and `POST /api/code/stop`;
  see [docs/VSCODE.md](docs/VSCODE.md).

### Changed

- **Tidier desktop and taskbar styles.** The taskbar is now styled in one
  stylesheet (`taskbar.css`) and the desktop icons in one (`desktop.css`);
  `base.css`, `shell.css` and `theme.css` used to set the same parts up to
  three times, and over half of those rules were overridden anyway. The look
  stays the same, with two fixes: a pressed desktop icon shrinks slightly
  again (the hover lift hid it), and an icon being dragged is no longer
  painted as hovered or selected.

- **Control Panel layout.** The Control Panel now opens on **All settings**,
  every page as a tile with one line on what it holds, grouped as Personal,
  Users & Files, Network & Security, Services and System (Storage moved to
  Users & Files, Mail to Services, Components to the top of System). The
  sidebar starts with your account card (it opens Profile), each page has a
  coloured icon tile, and group labels no longer fold away. Pages show their
  settings in rounded boxes with rows split by thin lines, under plain
  headings, and the tabs at the top of a page are a segmented control. Every
  page, tab, search result and link into the Control Panel works as before;
  administrator pages stay hidden from other accounts. A window opened with
  no page named now shows All settings instead of Profile.

- **Start menu layout, like Windows.** The search box sits at the top, the
  apps fill the middle as a grid of icons with their names (the description
  shows on hover) and scroll on their own, and a footer that never scrolls
  holds your account on the left (it opens Account settings) and
  Personalize, Display settings, Keyboard shortcuts, About RAST and Sign out
  on the right. Account settings and Sign out are always in view, on large
  and small screens, however many apps the menu lists. The menu keeps one
  height while you type, and search works as before.

### Fixed

- Desktop widgets stay tidy when the browser window is resized. A widget
  that has to make room lines up in a neat stack on its side of the desktop
  instead of jumping somewhere else, a stack keeps its order, and resizing
  back restores the layout you had.
- The clock panel (click the time on the taskbar) opens again; it failed
  before showing anything.

### Upgrade notes

- The database moves from schema v34 to v37 (share links, monitor history,
  taskbar position) on the first start; `rast update` takes a backup first,
  as always. Going back to 0.12.1 needs that backup restored.
- Server alerts are on after the update, with in-app notifications only.
  Change or turn them off in Control Panel → Alerts.
- VS Code is open to administrators once it is installed. Allow it for other
  accounts in their application rules, like Terminal.

## [0.12.1] - 2026-12-10

RAST now shares the server's video hardware with app packages: Control
Panel → Hardware lists GPUs and encoders, installs the software they need on
any distribution and lets administrators choose which apps use them;
Resource Monitor shows live GPU metrics; package servers run under users of
their own; and app packages can start sandboxed browser sessions (host API 12
and 13). RAST is now licensed AGPL-3.0-only. Database schema v33 → v34.

### Highlights

- **Control Panel → Hardware**: GPUs and video encoders with a grant per
  app, a Rescan, and Install rows for missing drivers and codecs (apt, dnf,
  zypper or pacman).
- **Live GPU metrics** in Resource Monitor: load, video engine load,
  video memory, temperature, power and clock per GPU; a sleeping GPU stays
  asleep.
- **Package servers under their own users** (`rast-app-<app id>`), each in a
  unit of its own with its own journal.
- **Browser sessions for app packages** (host API 13): each account gets a
  browser with its own user, profile and network namespace that reaches the
  public internet only. App packages that use them arrive in later releases.
- **Control Panel pages with tabs and sections**, as on the Network page.
- **Security**: lettre 0.11.26 for five SMTP advisories.

### Added

- **Browser sessions: host API 13, the session launcher and network
  isolation.** An app package whose manifest declares `app.server.sessions`
  (`{kinds, stream}`) and that an administrator switched on starts a browser
  per account with `POST /v1/sessions`; `GET /v1/sessions` (a long poll) lists
  requirements, running sessions and why others ended, and `DELETE
  /v1/sessions/{id}` stops one. The root helper's new `session` area (level 1)
  starts three units per session: a net unit (pasta), a browser unit that runs
  RAST's own program `rast session browser` (Xvfb, PulseAudio, Chrome or
  Chromium with fixed flags, a managed policy, its sandbox kept on and checked,
  and a DevTools relay only the package's user can open) and the package's
  stream program. Each browser has a user, a profile and a network namespace
  of its own; an nftables deny list (loopback, private and link-local ranges,
  cloud metadata, every address of the server) read back after loading, its
  own resolver and a pasta uplink with no port forwards keep it to the public
  internet. The helper unit gains `LimitNOFILE=65536` (the
  session walks keep a few descriptors per level), so an existing install runs
  `sudo rast terminal enable` once: it rewrites the unit, reloads systemd and
  restarts the helper (a plain restart keeps the old unit).
  Profiles are proven by a random token in the `trusted.rast.owner` attribute
  (`ino:<n>` on a file system without it) and a root-owned `profile.owner`
  marker; Chrome's disk cache is a folder of the session on disk, not in the
  profile; `status` reports disk use (`usageStale`, `unrecorded`), and
  sessions end with the details `addresses`, `disk`, `profile-changed` or
  `helper`; starts can refuse with `cancelled`, `profile_unmarked`, `disk`,
  `timeout` and `no_system_uids`. Host API 13 also adds a chunked upload into an
  account's files (`/v1/files/upload/…`) and `offset`/`length` byte ranges on
  `POST /v1/files/bytes` (with `X-Rast-File-Size`). Control Panel → Hardware
  gets a Browser sessions switch per app, running sessions with End, and the
  parts a session needs with Install rows (pasta, nftables, Xvfb, PulseAudio,
  Chromium or Chrome, GStreamer). Package windows get `ui.pickFiles`, File
  Station's file picker. New routes `GET /api/hardware/sessions`, `DELETE
  /api/hardware/sessions/{sessionId}` and `PUT
  /api/hardware/grants/{appId}/sessions`, the live event `hardware.sessions`
  and the activity log actions `hardware.session.start` and
  `hardware.session.end`. See [docs/APP-PACKAGES.md](docs/APP-PACKAGES.md),
  [docs/API.md](docs/API.md#hardware-admin) and
  [docs/TERMINAL.md](docs/TERMINAL.md#browser-sessions).
- **Hardware broker, host API 12 and Control Panel → Hardware.** App packages
  lease video encoders from RAST. `GET /v1/hardware` lists the devices an
  administrator allowed the app to use, and `POST /v1/hardware/leases`
  reserves room on one for an account's work (`video-encode`; the answer names
  the API, `nvenc`, `vaapi`, `v4l2` or `software`, and the GStreamer element).
  RAST picks the device: NVENC, VA-API, V4L2, then software, the least used
  device within an API, an awake GPU before a sleeping one. A lease opens no
  device and keeps no GPU awake. `DELETE /v1/hardware/leases/{leaseId}` ends
  one, and `GET /v1/hardware/leases` tells which leases RAST ended and why.
  Apps start with no grant, and the CPU needs one too. Grants are per app
  package and device (table `app_grants`, schema 34) and go with the package
  when it is uninstalled. Devices take 4 slots (NVENC, VA-API), 1 (V4L2) or
  max(1, ⌊cores ÷ 4⌋) (CPU) of 1080p60 encodes by default; administrators set
  0 to 32 per device. Control Panel → Hardware (System group, administrators)
  has tabs General, Devices, In use and Apps: each device with its codecs
  (Works, Needs <package>, or Not supported by this GPU), what is in use with
  an End button, and a switch per app and device, each with a plain-English
  line on what it is for; it follows changes live. New administrator routes
  (`GET /api/hardware/leases`, `DELETE /api/hardware/leases/{leaseId}`, `PUT
  /api/hardware/devices/{key}/slots`, `GET /api/hardware/grants`, `PUT
  /api/hardware/grants/{appId}/{key}`), live events `hardware.leases` and
  `hardware.grants`, and the activity log actions `hardware.grant`,
  `hardware.revoke`, `hardware.slots`, `hardware.lease.start`,
  `hardware.lease.end`. `hardware.changed` and `terminal.changed` are now in
  the known event kinds. See [docs/APP-PACKAGES.md](docs/APP-PACKAGES.md) and
  [docs/API.md](docs/API.md#hardware-admin).
- **Install missing video-encoding software from Control Panel → Hardware.**
  A codec that needs a package shows Install. `POST /api/hardware/install`
  (administrators) takes only a package the latest probe suggests, from a
  fixed list (the GStreamer plugin packages, the Intel and AMD VA-API drivers,
  `libnvidia-encode-<N>` and `libnvidia-decode-<N>`). The root helper runs apt
  in its own unit like Server components, a job shows apt's progress, and a
  Rescan follows. apt simulates the install first: NVIDIA libraries install
  only at the running driver's version and stop when apt would change any
  installed package; other packages stop when apt would remove one. Activity
  log action `hardware.install`.
- **Install on every distribution, from Control Panel → Hardware.** Install
  follows the server's own distribution and package manager (apt, dnf,
  zypper or pacman) instead of apt alone. Each encoder lists a neutral need
  ("Intel VA-API driver"), and RAST picks the package for the distribution
  (`system` and each row's `need` in `GET /api/hardware`). Every package manager
  simulates first and stops when the plan would change an installed package.
  Packages from third-party repositories (RPM Fusion, EPEL, Debian non-free,
  Ubuntu multiverse, OpenH264) name the repository with a how-to link while it is
  off; turning it on stays with the administrator. NVIDIA's video libraries
  come from NVIDIA at exactly the loaded driver's version when the
  distribution has no matching package: RAST downloads the installer over
  HTTPS, checks NVIDIA's checksum, and the root helper keeps only the video
  libraries, unpacked by RAST's own program in a unit without network (the
  installer never runs) into a root-owned folder, `<data_dir>/hardware/nvidia/<version>`,
  that only NVENC test units use. The root helper serves `hardware` 4 with the
  `nvidia-libs` action (`sudo systemctl restart rast-terminal.service`
  enables it; until then `POST /api/hardware/install` answers 409
  `helper_restart` for NVIDIA's download). The activity log's `hardware.install`
  line names the package, the manager or NVIDIA as the source, the shortened
  checksum and the files kept. Detection also scans the folders Arch
  (`/usr/lib`) and Fedora and openSUSE (`/usr/lib64`) use. See
  [docs/API.md](docs/API.md#hardware-admin), [docs/TERMINAL.md](docs/TERMINAL.md#nvidia-libraries)
  and [docs/COMPATIBILITY.md](docs/COMPATIBILITY.md#hardware--install).
- **WebSocket pass-through for app packages.** A manifest lists up to four
  paths in `app.server.webSockets`, and RAST takes the page's WebSocket on
  those paths to the package's server after the sign-in and access checks, a
  same-origin `Origin` and socket limits (8 per account and app, 32 per app, 32
  per server). The page's first message carries the CSRF token, which RAST
  keeps. Session and access are checked again every minute and at once on
  changes. Messages pass unchanged, up to 1 MiB from the page and 8 MiB from
  the app, within byte budgets. Close codes: 1008, 1009, 1011, 4401, 4403 and
  4408. A package that uses the field sets `minRastVersion` to the first RAST
  with host API 12.
- **Rescan beside leased devices.** Rescan skips devices that apps hold
  leases on and keeps their earlier results (`"kept": true`). The root helper's
  `hardware` version is now 3; an existing helper needs `sudo systemctl
  restart rast-terminal.service` (open root shells end). Until then Rescan
  answers 409 `in_use` while leases exist. See
  [docs/TERMINAL.md](docs/TERMINAL.md#hardware-probe).
- **Live GPU metrics in Resource Monitor.** A GPU section shows one card per
  GPU with its load, video engine load, video memory, temperature, power and
  clock where the GPU reports them, updated with every `monitor` sample. The
  snapshot carries `gpus[]` and a `gpu` component, and `GET
  /api/monitor/history?metric=gpu[&device=gpuN]` answers the last hour. Servers
  without a GPU show no section. Every account with Resource Monitor access
  sees the values; other accounts see labels such as "NVIDIA GPU", and no PCI
  address or helper message. NVIDIA load (NVML) and Intel engine load (GPU
  performance counters) come from a new transient unit,
  `rast-gpu-metrics.service`, that the root helper starts from a fixed
  template: its own fixed system user `rast-gpu-metrics`, no network, only the NVIDIA device nodes, no
  capabilities once its counters are open, and `BindsTo=rast.service`. AMD
  values and Intel's clock are read from `/sys` by RAST. A GPU that sleeps
  stays asleep: it is not read, and one that reads idle twice rests for 30
  seconds, so new load can show up to 30 seconds late. The helper's `hardware`
  version is now 2 (probes still accept 1); an existing helper needs `sudo
  systemctl restart rast-terminal.service` before NVIDIA and Intel load
  appear, and open root shells end. AMD and Intel xe GPUs are checked on
  test data only; no hardware check has run yet. See
  [docs/OPERATIONS.md](docs/OPERATIONS.md#gpu-metrics).
- **Hardware API for administrators** (`GET /api/hardware`, `POST
  /api/hardware/rescan`). It lists the CPU, memory, GPUs, accelerators, V4L2
  devices and disks, with the video codecs confirmed by test encodes that the
  root helper runs. An existing helper needs `sudo systemctl restart
  rast-terminal.service` before codecs are confirmed; open root shells end.
- **Package servers run under their own users.** The server program of each
  app package (RAST AI, RAST Web) runs as a system user `rast-app-<app id>`
  in its own unit, `rast-app-<app id>.service`, which the root helper starts
  through a new `app` request. The unit sees only the package's own folders
  under the data directory, stops with `rast.service`, restarts with a backoff
  and logs to its own journal (`journalctl -u rast-app-<app id>`). RAST and the
  program use two socket folders, `app/` and `host/`, and each side checks the
  other's user. The program reads its token from the credential
  `rast-app-token`; `RAST_APP_TOKEN` stays as the fallback. RAST starts the
  servers once the root helper serves `apps`: after updating, run `sudo
  systemctl restart rast-terminal.service` (open root shells end). Until then
  the servers stay stopped and App Center tells administrators what to do.
  Dump a package database as its user, for example `sudo -u rast-app-agent
  sqlite3 … .backup`. The existing data folders change owner on the first
  start. See [docs/OPERATIONS.md](docs/OPERATIONS.md#app-servers).
- **`app.server` live event** (administrators): App Center follows an app
  server's state, and `GET /api/appfiles` carries `server.needs` (`helper` or
  `helper-restart`) while the root helper is off or from before app servers.
- **`app_servers_same_user` setting** (`RAST_APP_SERVERS_SAME_USER`), for
  development only: it runs package servers as RAST's own user, as before,
  with a warning in the log. `scripts/run-local.sh` sets it.

### Changed

- **Browser sessions: Chrome opens no file dialog of its own.** The
  session's managed policy sets `AllowFileSelectionDialogs` to false. The
  RAST Browser package intercepts every file chooser over DevTools (its
  task 23: the person picks from the device or from their RAST files), and
  on Chrome 158 the interception still works with the policy off, in frames
  of other sites too. A chooser the package misses now opens nothing, where
  it showed the browser unit's file system before.
- **Browser sessions: pages cannot read the clipboard.** The session's
  managed Chrome policy sets `DefaultClipboardSetting` to 2:
  `navigator.clipboard` reads, and writes without the person's click or key,
  are refused, and no site can be granted more (a grant already in a profile
  is overridden). Copy and paste by keys and menus work as before. The RAST Browser package bridges
  the session's clipboard to the person's device (its task 22), so a granted
  site could otherwise read the person's last paste or replace their
  device's clipboard at any time.
- **Control Panel pages with several parts use tabs and sections.** Mail
  (Domain, Receiving, Sending, DNS records), Components (Component health,
  Host resources, Database), Settings (Preferences, Server configuration),
  Storage (Overview, Locations, Usage by account), Profile (Account, Sign-in
  & security, Sessions, App access) and Users & Groups follow Network's
  layout, a tab strip with sections of label/value rows, in place of tiles
  and cards; Shared folders, Update and Appearance use the same sections.
  Each part opens with a plain-English line on what it is for, and every
  action, form and confirmation stays.
- **The root helper accepts RAST's own processes and root.** Besides the `rast`
  uid, a peer must run in `rast.service`'s cgroup
  (`RAST_TERMINAL_PEER_UNIT`, default `rast.service`; empty turns the check
  off for development). Other processes of the `rast` account, such as a
  `sudo -u rast` shell, are refused; run `sudo rast terminal status` and
  `sudo rast doctor` as root.
- **Host API command and session routes are for RAST AI only.**
  `/v1/terminal/*`, `/v1/sandbox/*` and `/v1/users/{id}/window-sessions` answer
  other apps with 403 `not_granted`. An administrator rule for
  `/v1/terminal/*` follows later.
- Window-only apps (Craft apps, Code Editor) have neither a host socket nor a
  user.
- **License: RAST is now AGPL-3.0-only** (previously MIT). Releases up to and
  including `v0.12.0` remain MIT for everyone who obtained them (the original
  text is kept in [docs/LEGACY-MIT-LICENSE.md](docs/LEGACY-MIT-LICENSE.md));
  the new license applies to releases after `v0.12.0`. Self-hosting and forks
  stay free; distributing a modified version, or running one as a network
  service, requires making the modified source available under the AGPL. The
  name and logo are governed by the new [trademark policy](TRADEMARK.md);
  contributions require signing the [CLA](CLA.md). Commercial licensing is
  available from the maintainer for those who need non-AGPL terms.

### Fixed

- **Browser sessions start their uplink.** pasta started as root dropped to
  its user before it joined the session's namespace and then had no
  permission to, so every start ended with `uplink_failed`. The net unit now
  runs pasta as the stream slot's own net user, `rast-ses-<app>-n<n>`, from
  the start, with ambient `CAP_SYS_ADMIN` and `CAP_NET_ADMIN`, a bounding set
  of just those two, `RestrictNamespaces`, a `SystemCallFilter` and
  `ProtectProc=invisible`; the netns holder runs as the same user and
  inherits nothing beyond its stdin pipe and `/dev/null`. pasta also loses
  `--no-dhcp-dns` and `--no-dhcp-search`, passt-mode options it refuses. The helper creates the
  net users at the first start of each slot; an earlier `rast-ses-net` user
  is no longer used.
- **Browser sessions start their stream unit.** `systemd-run` refused the
  stream unit before making it, so every start that reached it ended with
  `unit_failed`: systemd takes `localhost`, `link-local` and `multicast` in
  `IPAddressDeny=` only as the whole value, and one rule per
  `SocketBindDeny=`. The stream unit's deny list now names the prefixes those
  words stand for (`127.0.0.0/8 ::1/128 169.254.0.0/16 fe80::/64 224.0.0.0/4
  ff00::/8`) before each of the host's own addresses, and denies TCP listeners
  with two `SocketBindDeny=` lines; what it denies is unchanged. The same list
  now also applies when the host's addresses change during a session. And
  `systemd-run` looks for the command on the host before it makes a unit,
  where the package's stream program (inside the unit at
  `/run/session/package`) is not: the host's `env` now starts it. The helper
  reports `env` with its requirements (`no_env` when it is missing; RAST
  shows it under media).

### Security

- **lettre 0.11.26** for RUSTSEC-2026-0665 to RUSTSEC-2026-0669 (published
  2026-12-09): five advisories about SMTP command and mail header injection
  in the mail library behind Mail Service and notification email.

### Upgrade notes

- The database moves from schema v33 to v34 (app grants) on the first start;
  `rast update` takes a backup first, as always.
- After updating, run `sudo rast terminal enable` once. It rewrites the root
  helper's unit (`LimitNOFILE=65536`), reloads systemd and restarts the
  helper, which starts the package servers under their own users and writes
  the browser sessions' Chrome policy. Open Terminal shells end with the
  restart. Until then the package servers stay stopped and App Center tells
  administrators what to do.

## [0.12.0] - 2026-12-03

RAST AI now writes in your own WordCraft window while you watch and edit
alongside it; WordCraft and PdfCraft save by themselves; WordCraft gets
Word's and Google Docs' fonts; administrators open the server's own
folders in File Station; and the 25 findings of RAST's first security
audit are fixed. Database schema v31 → v33.

### Highlights

- **RAST AI in your own WordCraft window**, live, with you editing in the
  same document, and the work goes on when your browser closes.
- **Autosave** in WordCraft and PdfCraft, switched with WordCraft's own
  **AutoSave** switch.
- **Word's and Google Docs' fonts** in WordCraft: documents in Times New
  Roman, Arial or Calibri keep their lines and pages.
- **Server folders (root)** in File Station for administrators and the
  accounts they allow.
- **Web page apps open and save your RAST files** and start in seconds
  after a reload.
- **Security**: the 25 findings of RAST's first audit are fixed (see
  below).

### Added

- **RAST AI works in your own app windows**: in WordCraft it writes in the
  WordCraft window on your desktop while you watch, and you can edit in the
  same window (its next step waits until you pause, and it hears that you
  worked there). An app package hands each step to the app's window on one
  of your open desktop pages (host API 10). When your page loads again or
  your browser closes during a step, the document goes on exactly as it
  was, from WordCraft's own copy RAST AI keeps after each step, in your
  window or in the app on the server, and the step runs again there; it
  comes back into your window when you open RAST again. "Save As
  /Docs/Report.docx" saves into /Docs (host API 11), and a batch step can
  wait on an earlier step's answer (`when`). Two documents in one WordCraft
  window that RAST AI saves under the same name each get a file of their
  own.
- **Live windows**: an app package can put a window on your desktop that
  shows work it does in an app's window on the server as it happens (RAST
  AI in WordCraft: the picture, its pointer, clicks and typing), with
  **Open chat**, **Stop** and **Open** for the file. It stays on your
  desktop, so it shows again when you open your browser later (host API
  9). You edit in it too: click into the picture and your clicks, typing,
  scrolling and pastes go to the app on the server (a Mac's Command key
  works as Ctrl there), while the app package waits for you to pause.
- **Autosave in WordCraft and PdfCraft**: a document with a file (opened
  from your files, or saved once) saves itself about 2 seconds after you
  stop typing, and every 30 seconds while you keep going, your own edits
  and RAST AI's alike. The window's unsaved mark (•) goes once it is saved.
  A new document's first Save still asks where it goes. **AutoSave**
  turns it off and on: in WordCraft, with WordCraft's own AutoSave switch
  (in its title bar; a browser locks the app's switch, so RAST's takes its
  place, in WordCraft's language, theme and size, and goes with its title
  bar on the File screen and in Focus); in PdfCraft, with a switch in the
  window's title bar. The window keeps its choice (also after a reload),
  and a new window of the app starts with your last choice in that
  browser.
- **Word's and Google Docs' fonts in WordCraft**: RAST keeps a set of fonts
  for the apps in its windows and WordCraft takes them as the fonts
  installed on this computer, in every account and browser. Documents set
  in Times New Roman, Arial, Courier New, Calibri and Cambria draw with
  fonts that measure the same (Tinos, Arimo, Cousine, Carlito, Caladea),
  line for line and page for page, and the font box picks from Google
  Docs' fonts (Roboto, Montserrat, Merriweather, Lora, Playfair Display,
  EB Garamond, Caveat, Lobster, Pacifico …) and a few more (Open Sans,
  Lato, Poppins, PT Serif …): 87 files, 26.7 MB, all under the SIL Open
  Font License. RAST fetches the set from Google Fonts once, checked file
  by file (size and SHA-256), into `<data_dir>/fonts`; an administrator
  may add more font files there (for example Aptos, which Microsoft offers
  for download) and every account gets them too. Each browser downloads
  the fonts once and keeps them; nothing goes into the account's storage.
  WordCraft's **Get the Missing Fonts** question closes by itself once
  RAST's fonts cover the document.
- **Server folders in File Station**: a **Server** location (with a *root*
  badge) shows the server's own folders, from `/`, read and changed as root
  through the Terminal's root helper. Browse, open and preview, download
  (with ranges), upload (also large, chunked uploads), new folder, rename,
  copy and move within the server and to and from Home and shared folders
  (as jobs), and delete for good (Server folders skip the recycle bin, and
  the dialog says so). New items are owned like the folder they land in; a
  replaced file keeps its owner and mode; a link is written through to its
  target; copies into Home belong to RAST and leave links behind. The
  details panel shows owner, group, mode and link; an open server folder
  looks again every 5 seconds, so changes made in a shell show up too.
  Administrators always have it; anyone else only when an administrator
  allows **Server folders (root)** for the account or one of its groups in
  Control Panel (a full root grant). The root folder, the top folders
  (`/etc`, `/usr` …), RAST's data, storage and configuration folders and
  the folders holding them stay put, and `/proc`, `/sys` and `/dev` are
  read only. Every change is in Activity Logs, marked "as root". Needs the
  root helper restarted once after updating:
  `sudo systemctl restart rast-terminal` (open root shells end).
- **Your RAST files in web page apps** (the Craft apps from App Center, and
  any web page app): the app's own **Open** chooses from File Station (the
  files the app opens, or every file) in place of the browser's file
  dialog, and what the app would download is saved in a folder you pick.
  Saving a document opened this way writes that file.
- **Web page apps start in seconds** after a reload of the desktop: the
  app's own files (PdfCraft's 117 MB, WordCraft's 71 MB) stay in this
  browser after its first start, and the window shows the app's icon and
  name until the app runs, with the download's progress the first time. A
  document picked with the app's own Open opens again after the reload.
- **Reload offer after an update**: an open desktop page offers **Reload**
  to use the new version (it notices when live updates reconnect).
- **Apps that open windows as you** (Control Panel → Profile, host API 8):
  which app (RAST AI) may open which app's windows on the server as you
  (File Station, Mail, Resource Monitor, Activity Logs), each allowed with
  your password and withdrawn with one click
  (`/api/auth/window-consents`).

### Changed

- AI Agent is now called **RAST AI** everywhere RAST shows it (Control Panel
  app list, Ask AI, groups, docs). Its package id `ai-agent`, app id `agent`
  and `/api/ai/*` stay the same, so installs, data and updates carry on.
- Opening a file again in a web page window that already has it open reads
  it again (it may have changed since), unless the window has unsaved
  changes of its own.
- Turning on 2-factor authentication asks for your password
  (`POST /api/auth/2fa/confirm` takes `password`), and making new recovery
  codes asks for a current 6-digit code or an unused recovery code
  (`POST /api/auth/2fa/recovery-codes` takes `code`); both answer 403
  without them.
- Account lockout counts wrong passwords per name **and address**, so a
  stranger's guesses lock out only the stranger (migration
  `0032_login_lockouts`).
- An app's window on the server (host API 8) opens as one app only (File
  Station, Mail, Resource Monitor or Activity Logs), with your consent,
  from this server only, for at most 12 hours (migration
  `0033_window_sessions`).
- Sandbox Studio is for administrators only, whatever an access rule says;
  a Studio app stops when its owner stops being an administrator.

### Fixed

- PdfCraft and WordCraft windows open their document again after a reload
  on a busy computer: a window waits for an app that opens files to start
  (it gave up after 4 seconds and showed the app's start screen).
- App Center shows a catalog published within minutes after RAST started
  (the catalog watch took it as the one already seen until the next full
  check, hours later).
- RAST AI gets its answers from a web page app that reads requests only
  while it draws (PdfCraft 0.23): the window wakes the app while a request
  waits.

### Security

From RAST's first security audit (run 1); each fix has its regression test.
Details: [security-audit-remediation.md](security-audit-remediation.md).

- **Mail**: drafts stay with their author and keep only inert formatting;
  attachments go out as `application/octet-stream`; the SMTP listener takes
  at most 4 messages at once with a 10-minute deadline, keeps a disk
  reserve, reads at most 50 recipients per header and defers mail whose
  sender checks run past 30 seconds; fetched mail is routed by the
  provider's envelope header only; the newest `Authentication-Results`
  header decides; a conversation shows only the messages of addresses you
  hold, and only RAST's own requests mark it read.
- **Sign-in and sessions**: current-password checks of a signed-in session
  count against the sign-in limits; a successful sign-in keeps the
  address's earlier failures (rate limit and Auto Block); the live event
  stream ends as soon as its session is revoked.
- **App windows and the host API**: window sessions are bound to the app
  grant, the server and one app, and end after 12 hours; host API file
  reads go through one no-follow descriptor; only RAST's own windows serve
  a web page app its files.
- **Packages and Studio**: package check output is read through RAST's own
  descriptors; imported package commands stay off root's `PATH`; Studio
  apps serve files only from inside their project and leave RAST's cookies
  alone.
- **Shared folders**: a new shared folder or group workspace gets a folder
  of its own, never one a live share already uses.

### Upgrade notes

- Database schema v31 → v33 (`0032_login_lockouts`, `0033_window_sessions`).
  Migrations run forward only: roll back by stopping RAST, restoring the
  backup taken before the update, then installing 0.11.0.
- **Server folders** need the root helper restarted once after the update:
  `sudo systemctl restart rast-terminal` (open root shells end).
- On its first start RAST downloads its 87 fonts (26.7 MB) from
  `raw.githubusercontent.com` in the background, checked file by file.
- RAST AI 1.20.0 (App Center) works in your own WordCraft window with
  RAST 0.12.0 (host API 10 and 11); with an older RAST it works in the app
  on the server, as before.

## [0.11.0] - 2026-11-30

### Added

- **Control Panel → Security**, laid out like a NAS control panel: tabs
  Security, Account, Firewall, iptables, fail2ban, Protection, Certificate
  and Advanced, each with blue section headings and Reset / Apply at the
  bottom.
  - *Security*: sign out browsers after a period without activity (logout
    timer, shared by every RAST tab of a browser), sign everyone out when RAST
    restarts, the web protections RAST always sends (CSRF, CSP, frame
    ancestors, secure cookies) and the trusted proxies.
  - *Account*: enforce 2-factor authentication for administrators or all
    users (moved here from Settings), and account lockout with its number of
    failed sign-ins and lock time.
  - *Firewall*: turn ufw on or off (with a check of open ports first),
    firewall notifications, and the rule list with Create and Delete (ufw
    rules written through the root helper, checked word by word and audited);
    blocked packets per hour with top sources and ports, and open ports and
    who can reach them.
  - *Protection*: Auto Block turns away an address after too many failed
    sign-ins within some minutes (for a number of days or for good), with an
    allow list and a block list (addresses or networks).
  - *Certificate*: the SSL certificates of this server's domains as a list,
    each with its expiry date in its status colour and details under its
    chevron. Domains of RAST's address, Cloudflare Tunnel, nginx, Apache and
    Caddy are found by themselves, more can be added (any port), and each is
    checked with a TLS handshake every 6 hours. Administrators get a
    notification before one expires (14 days by default, adjustable), at 3
    days, when it expires and when a check keeps failing.
  - *Advanced*: how the CPU stands against Spectre, Meltdown and their kin,
    and whether the kernel starts with `mitigations=off`.
  - *iptables* and *fail2ban*: see below.
  Administrators also get a notification when the firewall or fail2ban stops,
  and when Auto Block blocks an address. Every tab follows changes live.
- **Control Panel → Security → iptables**: every iptables rule as a table
  per chain (IPv4 and IPv6, Filter and NAT), with each chain's policy, the
  program that made it (ufw, Docker, fail2ban, Tailscale…) and a click from a
  rule to the chain it jumps to; the raw `iptables -S` output below.
- **Control Panel → Security → fail2ban**: install fail2ban with one click,
  turn it on or off, set SSH protection (failed sign-ins within minutes ban
  an address for some minutes or for good, addresses never banned), see each
  jail with its banned addresses (Ban / Unban) and failed SSH sign-ins.
  RAST writes its settings to `/etc/fail2ban/jail.d/rast.local` and checks
  them with `fail2ban-client -t` before reloading.
- **One-click installs** from Control Panel → Security: fail2ban, ufw (on the
  Firewall tab when the server has no firewall yet) and the CPU's microcode
  package (Advanced), with apt's progress live in place of the button.
- **Control Panel sidebar** in groups (Personal, File Sharing, Connectivity,
  System) that fold away and stay folded, with a search box that finds pages
  and the tabs inside them (for example "iptables", "2fa", "dns").
- **Control Panel → Network** (read-only), in the same style: *General*
  (server name, default gateway, DNS servers, search domains, proxy, and the
  netplan files that set the network up), *Network Interface* (every
  interface with its state, addresses, DHCP, MAC, MTU, link speed, Wi-Fi
  network and signal, hardware and live traffic; Docker networks and
  container links folded away) and *Static Route* (IPv4 and IPv6 routing
  table). It looks again every 5 seconds while open.
- **Backup → full-server rollback snapshot**: besides RAST's database and
  configuration, a backup can hold the server itself (`/etc`, `/srv`,
  `/opt`, `/usr/local`, `/var/www`, `/home`, `/root`, cron, the package and
  service lists), Docker volumes and dumps of PostgreSQL, MySQL/MariaDB,
  MongoDB and Redis found on the host. Archives use pigz and stay on one
  file system. `sudo rast restore --from … --system --yes` brings the whole
  server back, optionally re-importing the databases and reinstalling the
  packages.
- **Backup → off-site copies** to S3-compatible storage (Cloudflare R2, AWS
  S3, Backblaze B2, MinIO), with the secret key stored encrypted; old
  copies there can be pruned along with the local ones.
- **Backup → Test restore**: restores an archive into a throwaway folder and
  checks it (database integrity, server snapshot, Docker volumes, database
  dumps) without touching the live server; a button on the toolbar and on
  every archive.
- **Backup retention** of 1 to 7 days: older backups are removed by
  themselves.
- **Required 2-factor authentication**: when it is required for
  administrators or everyone, an account without 2FA is asked to set it up
  right after signing in, before anything else opens.

### Changed

- Pages update by themselves, so their Refresh buttons are gone: Control
  Panel → Profile, Network and Security (a "Live" mark shows the last look),
  Mail, Studio and Docker. Terminal opens by itself once it is turned on.
  Open dialogs (Recently turned away, Allow/Block List) update live too.
- Control Panel → Settings shows the 2FA requirement and links to Security
  → Account, where it is set.

### Upgrade notes

- Database schema v31 (migration 0031, backup retention days). Going back to
  0.10.x needs the backup `rast update` makes before it.
- The firewall, iptables and fail2ban pages, the one-click installs and
  full-server snapshots work through the root helper: turn it on once with
  `sudo rast terminal enable` if Terminal is off.

## [0.10.1] - 2026-11-30

### Added

- **Per-user Two-Factor Authentication (TOTP 2FA).** Every account can enable
  RFC 6238 TOTP 2FA from **Control Panel → Profile → Two-factor
  authentication** by scanning the setup QR code (or entering the Base32 key)
  in Google Authenticator, Microsoft Authenticator, 1Password, Bitwarden,
  Authy, or Apple Passwords, with 8 single-use recovery codes. When enabled,
  sign-in requires username and password first, followed by a 6-digit
  authenticator code or recovery code (`/api/auth/login/2fa`). Administrators
  can see 2FA status and reset 2FA for locked-out accounts.

### Fixed

- **Realtime re-subscription reliability.** `RealtimeStore` now cleans up and
  re-attaches stream listeners cleanly when all subscribers for an event kind
  leave and subscribe again (e.g., closing and reopening Mail).
- **Mail viewer theme and refresh handling.** HTML messages without an explicit
  light page canvas follow the active RAST theme instead of forcing a white
  background, and concurrent mail refreshes are queued cleanly without racing.

## [0.10.0] - 2026-11-30

### Added

- **Control Panel for every account (with restricted non-admin access).**
  Control Panel is now always open to every signed-in user (cannot be denied
  by group or direct policy, and the desktop context menu enables it for all
  accounts). Non-administrators can manage their own **Profile** and
  **Appearance**, and view read-only pages for **My Groups** (their own groups
  and effective app access), **Shared folders** (only folders granted to them),
  **Storage** (personal quota, used space and file breakdown), **Mail** (own
  addresses and service status) and **Components** (service health status and
  safe basic system info via `GET /api/system/summary`, without exposing
  server paths, other users, database sizes or configuration). Administrator
  sections (**Update**, **Settings**) remain hidden and all administrative
  endpoints stay role-gated.

### Fixed

- **Control Panel and Mail update live.** The browser listened only for a
  fixed list of event names, so `mail.changed` and `system.update` never
  reached Mail or Control Panel → Update; it now listens for every kind an
  app subscribes to. Control Panel → Mail follows other administrators'
  changes, the queue, mailboxes fetched elsewhere, the mail server and
  incoming mail (new `mail.admin` event), and redraws the status inside its
  open dialogs. Mail follows settings, new shared addresses and group
  membership. Profile and the Users sessions list follow sign-ins, sign-outs
  and revoked sessions (new `session.changed` event); Users shows sign-ins
  and lockouts as they happen.
- **Every app updates live.** Applications hears Docker's own change stream
  (a new `events` op of the Docker helper passes on `docker events` as type
  and action only), so containers that crash, stop or start outside RAST,
  and images or volumes other tools change, show at once, also on an open
  container page; the container list poll drops from 8 s to a 32 s
  fallback. Sandbox Studio follows projects changed, started, stopped or
  ended elsewhere and new log output (`studio.changed`, `studio.logs`)
  instead of polling logs every 3 s. Terminal lists shells opened, closed or
  ended in another window or device (`terminal.changed`). The desktop's
  taskbar and Start follow the signed-in account's own changes.

## [0.9.24] - 2026-11-30

### Added

- **Mail: every way in and out** (migration 0028, [docs/MAIL.md](docs/MAIL.md)).
  Receiving now also works through RAST's own SMTP server on port 25
  (STARTTLS with your certificate or one RAST makes, SPF/DKIM/DMARC checks,
  never a relay), mailboxes elsewhere fetched over IMAP every two minutes
  (Gmail, Outlook, hosting providers, …), and a webhook for Mailgun,
  SendGrid, Postmark or anything that posts the raw message: side by side
  with Cloudflare Email Routing. Sending goes through Cloudflare, any SMTP
  service (with presets), or straight from this server to the recipients'
  servers, signed with a DKIM key RAST makes: a public IP address is enough.
  Mail to other domains waits in a queue and is tried again for up to three
  days. **Control Panel → Mail → DNS records** lists and checks MX, A, SPF,
  DKIM, DMARC and PTR. **Allow ports below 1024** adds the systemd drop-in
  for port 25 through the terminal helper.

- **Mail** (new app, migration 0027, [docs/MAIL.md](docs/MAIL.md)): email
  on the server's domain in a Gmail-like window. Every account gets
  `username@domain` by itself; administrators make shared addresses
  (`dev@domain`) for accounts and groups, and one account may hold many.
  Inbox, Starred, Sent, Drafts, All mail, Spam and Trash per address or all
  together; conversations; Gmail-style search (`from:`, `has:attachment`,
  `is:unread`, …); compose with Cc/Bcc, attachments, formatting and drafts
  kept while typing; replies, reply all and forwards; HTML mail in a
  sandboxed frame without scripts and with web pictures on request; a
  notification for new mail. Mail between the server's addresses stays on
  the server; mail from outside arrives through a Cloudflare Email Worker
  that signs what it posts to `POST /api/mail/inbound`; mail to outside
  leaves through Cloudflare Email Sending or any SMTP server.
  **Control Panel → Mail** sets the domain, receiving (secret, Worker code,
  steps), sending (Cloudflare token or SMTP, Test) and the addresses.
  `users`-scope backups include the messages (`users/mail/`).
- **Control Panel → Update**. RAST looks for a new release on GitHub
  (90 s after it starts, then every 6 hours, or on **Check now**), and
  tells administrators once per version in Notification Center. The page
  shows this version, the new one and its notes. **Update now** backs up
  the database, installs the new release through the root terminal helper
  (`rast update --version <new>` as root) and restarts RAST. The page
  follows the restart, and the outcome arrives as a notification. Without
  the helper the page shows `sudo rast update`. **Restart helper** brings
  the root helper onto the installed version. API: `GET
  /api/system/update`, `POST /api/system/update/check`, `.../install` and
  `.../helper-restart` (administrators).
- **Shared workspace for a group** (Control Panel → Groups → edit a group,
  migration 0026). One switch gives the group a shared folder named like
  it (`/shared/<group>`, made when missing; a shared folder of that name is
  taken over), Read & Write for every member whatever the folder rules
  say, first in each member's File Station with a group icon. Members keep
  their own home. Turning it off, or deleting the group, keeps the folder
  and its files. Audited `group.workspace_update`.
- Host API 6: commands on `/v1/terminal/run` take environment variables
  (`env`), kept out of the command's text; an older terminal helper runs
  them without and says `envDropped`.
- Host API 7: `GET /v1/groups` tells each group's shared workspace folder
  (AI Agent gives such a group a space of its own).

### Fixed

- The terminal helper's environment test reads the shell's command line
  with `ps` where `/proc` is missing, so the macOS build passes again.

### Security

- `cargo audit` in CI ignores RUSTSEC-2023-0071 (Marvin timing side
  channel in `rsa` 0.9, pulled in by `mail-auth` for the DKIM signing key)
  until `mail-auth` moves to the patched `rsa` 0.10. The key signs outgoing
  mail in the queue, so no per-signature timing is visible from outside.

## [0.9.23] - 2026-11-29

### Added
- **Universal bottom-right notifications & persistent Notification Center**: SQLite-backed per-user notification history (`0025_notifications.sql`, `/api/notifications`), real-time SSE sync (`notification.created`, `notification.changed`), and a tray bell Notification Center with unread badges, `All` / `Unread` / `Alerts` filters, Do Not Disturb, Mark all read, Clear, and click-to-open target apps.
- **All apps supported (current and future)**:
  - Built-in & Window SDK v1 apps receive an app-scoped `ctx.toast` (automatically labelled and persisted) plus structured `ctx.notify(...)`.
  - Web page apps can dispatch `<app>:notify` or call `window.rastNotify(...)` via `web_bridge.js` (also added to `rast-package-template`).
  - Packaged app servers gain Host API v5 `POST /v1/notifications` over `host.sock`.
- **Automatic system activity notifications**: background jobs (backups, package installs/updates, file tasks, Docker, Sandbox Studio) and Studio app packaging emit notifications upon completion or failure.

## [0.9.22] - 2026-11-29

### Changed

- **Non-destructive wallpaper display framing & zoom.** Uploaded wallpapers now
  stay untouched at full original resolution on the server; framing adjustments
  (focal point `cropX`/`cropY` and display `cropZoom`, schema v24) are stored
  as lightweight appearance settings and applied at display time. Open
  **Adjust framing…** in **Personalize** or **Control Panel → Appearance** (or
  the framing button on any uploaded wallpaper) to drag and zoom with live
  desktop preview at any time without re-uploading or duplicating files.

## [0.9.21] - 2026-11-29

### Fixed

- **AI Agent can work in PdfCraft and FigCraft.** They put their page
  command API (`window.pdfcraft`, `window.figcraft`) on the page only when
  its address says `?control`, which RAST's web page windows never did, so
  AI Agent's `use_app` found no commands there. RAST now opens every web
  page window's page with `?control` (the Craft web host contract's
  opt-in; pages that know no such flag ignore it), in the browser and in
  AI Agent's windows on the server.

### Added

- **Interactive crop dialog for custom wallpapers.** Choosing a custom image in
  **Personalize** or **Control Panel → Appearance** now opens a crop modal with
  **Match screen**, **16:9**, **21:9**, **4:3**, and **Original** presets, drag
  repositioning with edge clamping, zoom controls, live output dimension
  preview, and a **Use original** bypass option.
- **Sandbox Studio and `/app/<slug>` deployments.** Run, preview, and deploy
  web or desktop apps directly from Sandbox Studio, or package them as RAST
  apps.
- **App packages grouped under Apps in App Center.** Package apps (such as Code
  Editor and Craft apps) now group alongside apps while language runtimes stay
  under Runtimes.
- **Refreshed README and daily repository activity badges.** Updated
  documentation, refreshed clean screenshots, and added GitHub-native daily
  download and view badges published to the `repo-stats` branch.
- **Commands outlive a restart of RAST (host API 4).** A command an app
  sends with a `runId` (`/v1/terminal/run`, `/v1/sandbox/run`) runs to its
  end in the terminal helper while RAST restarts, and its answer is kept
  for an hour (`/v1/terminal/run-result`, `/v1/sandbox/run-result`). AI
  Agent uses it to go on with a reply after RAST restarted, also when the
  reply itself deployed RAST. The root helper keeps answers after
  `sudo systemctl restart rast-terminal`; until then it answers as before.

- **Web page apps keep their settings and what they store.** Their pages
  run in a sandbox without browser storage, so WordCraft and the other
  Craft apps started fresh every time: the theme, recent items, "Don't show
  this again" and added fonts were gone. RAST now gives the page
  `localStorage` and IndexedDB and keeps both for each account on the
  server (`/api/webstorage/<appId>`, schema v22): they come back in every
  window and follow the account to other browsers. Each account has its
  own; one app keeps at most 256 MB for an account (5 MB of it in
  `localStorage`, as browsers allow).
- **Apps' windows on the server (host API 2).** An app's server can now run
  a web page app for an account on the server, as AI Agent does so its work
  in WordCraft goes on after the person closes RAST: `/v1/info` gives RAST's
  own address (`localUrl`), `/v1/users/{id}/apps/{appId}` the app's page,
  `/v1/files/bytes` reads and writes an account's files as they are (up to
  64 MiB), and `/v1/users/{id}/webstorage/{appId}/…` reaches the account's
  storage of the app.
- **Every app's window on the server (host API 3).** An app's server may
  open a session of an account for a window of RAST's own window code on
  the server (`/v1/users/{id}/window-sessions`, 12 hours at most, listed
  in the account's Sessions as "RAST app window on the server" and
  audited as `auth.window_session`): RAST's page at its own address with
  `?window=<appId>` then shows that app's window alone, maximized, and
  saves nothing of the desktop. AI Agent works in Code Editor, File
  Station and the other apps this way with the person's browser closed.
  `/v1/users/{id}/apps` says each app's `window` kind, and RAST takes
  changes from its own address on the server as from its public one.
- **Any web page app can take RAST files and other apps' requests.** The
  web bridge takes an element marked `data-rast-app` (with an id) as
  well as a Craft app's canvas, and an app's `ready` event as its start,
  so a plain web app (such as the package template's example) follows the
  same contract as the Craft apps.

### Fixed

- Apps writing a text file larger than 2 MB through the host API
  (`/v1/files/write`) were refused before RAST's own 10 MB limit applied.

## [0.9.20] - 2026-11-28

### Added

- **Craft apps work with your RAST files.** A web page window whose app
  follows ArtCraft's Craft web host contract (WordCraft, PdfCraft, CADCraft,
  GridCraft, FigCraft, DeckCraft, FilmCraft, LightCraft) now runs in its
  same-document host mode: RAST serves the page with a small bridge script,
  in the same sandboxed origin. The window opens the file it was opened with
  (`{ path }`, as File Station's "Open with" and AI Agent pass it); Save
  writes that file back; Save As and exports ask for a folder (and before
  replacing a file). The title shows the file and a dot while there are
  unsaved changes. The app still reaches nothing of RAST: only the window
  talks to it, and the window decides where a save goes.
- **Apps can ask other apps' windows to do something.** `ctx.onRequest`
  lets a window answer requests; `ctx.desktop.request(appId, method,
  params)` hands one to the app's topmost window (opening the app first when
  none is open). A Craft web page window answers through the app's page
  command API (`window.<app>.request`: its commands, document and window
  state, typing, screenshots), so AI Agent 1.8.0 can work in it.
- The host API's app list says which apps' windows may answer requests
  (`commands` in `GET /v1/users/{id}/apps`).

### Changed

- A web page window may name the files it opens (`app.window.opens`), so
  File Station offers "Open in <app>" for them; RAST 0.9.19 refused `opens`
  on web page windows.
- A web page window's page is fetched again each time (it carries RAST's
  bridge); its address changed once, so pages browsers kept from before
  load anew. The app's other files stay cached for good.

## [0.9.19] - 2026-11-28

### Added

- **Ask AI from RAST's apps.** File Station (an item's menu), Activity Logs
  (an entry's details), Resource Monitor (the toolbar, with the latest
  readings), Docker (a container's logs) and Terminal (the selection, or
  the latest output) open AI Agent on a new chat with that text in its
  message box, for the person to finish and send. The action shows for
  accounts that may open AI Agent; it fills the message box with AI Agent
  1.7.0 or later.
- **An account's apps in the host API.** `GET /v1/users/{id}/apps` lists the apps
  an account may open, with the files each one opens, so an app such as AI
  Agent can open them for that person.
- **Open with.** An app's window can name the files it opens
  (`app.window.opens`: a kind such as `text`, `image` or `pdf`, or an
  extension like `.py`). File Station offers "Open in <app>" for those
  files in the item menu, the details panel and the preview, and a file
  without a preview opens in the first such app on a double-click. The app
  opens with the parameters `{ path }`.
- **Web page windows.** An app's window may be a web page
  (`app.window.entry` ending in `.html`), such as the Craft apps'
  WebAssembly builds. The desktop shows it in a frame sandboxed without
  `allow-same-origin`: it runs in an opaque origin with no session, no
  access to RAST's API and no storage, so its settings last until the
  window closes. RAST serves the page's folder at `/api/appweb/<key>/…`
  (the key is an HMAC of the app's id, version and revision with the
  server's secret, handed out only with `/api/appfiles` to accounts that
  may open the app), with `.wasm` as `application/wasm`, CORS for the
  opaque origin, a policy that allows the page's inline scripts and
  WebAssembly inside the sandbox, and immutable caching. Clicking into the
  frame brings its window forward.
- **Server components in App Center.** A new section lists parts of the
  operating system that RAST's apps use, installed by an administrator
  with one click: LibreOffice (Writer, Calc, Impress), which AI Agent uses
  to show Word, Excel and PowerPoint files as pages. apt installs a fixed
  list of Ubuntu packages from the server's own sources, in a systemd unit
  started by the root terminal helper, so a long download finishes even if
  RAST restarts; the tile shows apt's progress. Its page lists the parts,
  what Install adds and the installed version. `POST
  /api/packages/components/{id}/install`; `GET /api/packages` lists
  `components`.
- **Web pages in frames.** The page policy lets frames show HTTPS sites
  (`frame-src 'self' https:`), for AI Agent's panel, which opens a linked
  web page beside the chat when the site allows framing. Each one is a
  sandboxed frame of the site's own origin: it reaches nothing of RAST's.
  Scripts, styles and connections stay RAST's own.

### Changed

- **App Center apps open for every account, with their own icon.**
  Installed package apps join the access policy: they appear in group and
  account rules, the Applications folder and pinning. An app with only a
  window (no server program) does just what the person could already do
  through RAST's API, so every account may open it unless a rule says
  otherwise; apps with a server program still need an administrator's
  grant. The desktop shows each package app's own icon (from its manifest,
  or the catalog's when the manifest has none) wherever app icons appear.
- **The catalog builder takes any app package**, beyond AI Agent: releases
  tagged `<id>-v<version>` in the package's `releaseRepos`, checksums from
  `SHA256SUMS`, build-provenance attestations verified; a window-only app
  needs no server program. A web page app's catalog version notes that
  RAST shows it in a sandboxed window of its own origin, and app packages
  besides AI Agent are credited to their repository's release workflow.
- **New package releases show within minutes.** Between the full catalog
  checks (every `packages_check_interval_minutes`), RAST looks every three
  minutes whether the published catalog changed (HEAD requests: each
  redirect's target and the file's ETag, date and size) and checks it
  then. App Center, and apps with their own Update button such as AI
  Agent, show a new release soon after it is published, without a restart.

### Fixed

- **AI Agent's sign-ins get their OAuth clients again.** App packages start
  with a cleared environment, so since AI Agent became a package its
  Antigravity, Gemini CLI and iFlow sign-ins lost `RAST_*_CLIENT_ID` /
  `RAST_*_CLIENT_SECRET` from `/etc/rast/rast.env`: a token refresh failed
  with "sign-in needs its OAuth client". RAST now passes an app package
  exactly those settings (names `RAST_<NAME>_CLIENT_ID` and
  `RAST_<NAME>_CLIENT_SECRET`) from its own environment, nothing else.

## [0.9.18] - 2026-11-28

### Changed

- **AI Agent moved out of RAST.** Its source, tests, API reference and
  releases live in the package repository
  ([Enricko/rast-packages, `apps/ai-agent`](https://github.com/Enricko/rast-packages/tree/main/apps/ai-agent)),
  built against a pinned RAST commit, so AI Agent changes ship as App Center
  updates without RAST changes. RAST no longer contains a built-in AI
  Agent: install it from App Center (a server that used the built-in one
  keeps its data: the package takes it over on its first start, as
  before). The `rast-ai-agent` program, `migrations-agent/` and
  `.github/workflows/ai-agent.yml` left this repository; AI Agent's changes
  since 0.9.17 (1.1.0–1.3.0) are in its own changelog.
- `rast catalog discover` takes AI Agent's versions from
  `packages.ai-agent.releaseRepos` (GitHub `owner/name`, newest home first;
  default `Enricko/rast`) and verifies each archive's build provenance
  against the repository that released it.
- **AI Agent installs and updates from its own tile in App Center.** When
  the catalog offers AI Agent's package, the AI Agent tile under Apps says
  which version is available and offers Install (later Update, with the
  progress on the tile), and opens the package's page with its versions.
  The package no longer shows a second "AI Agent" tile under Runtimes; the
  Updates view still lists it when an update is ready. App Center's package
  list names the app an app package provides (`appId`).

### Added

- **Package Center apps' open windows follow an update.** When an app
  package changes version (updated in App Center, or from the app itself),
  its open windows open again on the new version, where they were and with
  what they kept (parameters, scroll, typed text, dialogs), without a page
  reload.
- `api::router_with(state, routes)`: more signed-in routes behind RAST's own
  sign-in and app access checks (AI Agent's tests mount its API with it).
- Database schema v21: plan sign-ins of one person to the same plan become
  accounts of one provider in the AI Agent data an older RAST kept, before
  the package takes it over.

### Fixed

- **File Station shows PDFs in Chrome again.** Its preview put the PDF in a
  sandboxed frame, where Chrome refuses to show PDFs (a "blocked" page
  icon); the frame is now a plain one, and the preview's own `sandbox`
  content security policy still keeps anything in the file from running.

## [0.9.17] - 2026-11-27

### Added

- **AI Agent**, a new app installed from App Center: chat with AI agents on
  models an administrator connects. Providers: Anthropic, OpenAI, DeepSeek,
  OpenRouter, a local Ollama or any OpenAI-compatible endpoint, as many
  accounts of each as needed (API keys are stored encrypted and never shown
  again). Administrators set up agents (a personality, a model and skills),
  skills (reusable instructions) and limits (which providers an account or
  group may use and how many tokens per day and month), see usage, and can
  read everyone's chats (each read is recorded in the activity log). Each
  account has its own chats; replies are written on the server and stream
  live to every open page, so a reload or another device picks a reply up
  where it is, and Stop works from any of them. Reasoning models show their
  thinking; replies render Markdown (code blocks with Copy, tables, lists).
  Database schema v11.
- **AI Agent tools**, each asking first: agents can list, read, find and
  write the person's files (with File Station's checks and quota), run a
  command (administrators: as root on the server through the Terminal
  helper; accounts granted Terminal: in their own sandbox), open public web
  pages and search the web (Brave, Tavily or SearXNG, set up under Settings →
  Tools). Every call shows as a card in the chat with what it would do
  (the command, the file's content) and runs only once the chat's owner
  allows it; "Allow for this chat" skips asking for that tool (never for
  commands), and writing a message or Stop instead skips the request. A
  waiting request survives reloads and restarts; calls that ran are in the
  activity log. Administrators choose each agent's tools. DeepSeek's thinking
  models get their reasoning back between tool steps, and models without
  tool support answer without tools. Database schema v12.

- **26 AI providers** to choose from when adding one: Anthropic, OpenAI,
  Google Gemini, xAI, DeepSeek, Mistral, Moonshot Kimi, Z.ai, Alibaba Qwen,
  MiniMax; OpenCode Zen and OpenCode Go, OpenRouter, Vercel AI Gateway, Hugging
  Face; Groq, Cerebras, Together AI, Fireworks AI, NVIDIA NIM; Ollama, LM
  Studio, vLLM, llama.cpp; and any OpenAI- or Anthropic-compatible endpoint.
  OpenCode's models each go over their own protocol (Claude over Anthropic
  Messages, the rest over chat completions), read from its model list; free
  models only OpenCode's apps may call are left out of the list.

- **Effort and permissions in AI Agent's message box.** An Effort chip sets
  how hard the model thinks in a chat (Auto, Low, Medium, High, Max; sent as
  Claude's effort or the OpenAI-style `reasoning_effort`, lowered when a
  model does not have that level), and new chats start from the last one
  chosen. A permission chip chooses what the agent may do without asking:
  ask every time, read files, change files, files and the web, or
  everything (commands too: as root for administrators, who confirm it
  once; read-only on the server for everyone else). Database schema v13.

- **AI Agent on the server, read-only for everyone but administrators.**
  New tools list and read the server's own files. For accounts that are not
  administrators, agents may read only what any account on the server could
  read, never RAST's data, people's files (those go through the file tools
  and their permissions), home folders, network and account secrets, other
  processes' details, or files whose name says secret (`.env`, keys,
  `*password*`, databases); secret values in what they read show as
  `[hidden]`. Their commands now run on the server too, but read-only: as
  `nobody` in a throwaway systemd sandbox where the whole file system is
  read-only (a scratch `/tmp` is discarded), the same places are hidden,
  there is no network, no privileges can be gained, other processes are not
  visible, and services can be checked but not started or stopped. Changes
  stay limited to their own RAST files and the shared folders they may
  write to. Administrators can turn this off under Settings → Tools.

- **AI spending and weekly limits, and usage per account.** Limits can now
  cap tokens per day, week (Monday to Sunday) and month, and spending in
  dollars per day, week and month. Prices come from each provider's model
  list where it publishes them (OpenCode, OpenRouter) and can be entered or
  changed per model under Providers; every reply keeps the cost it had when
  it was made. Settings → Usage shows each account's tokens today, this week
  and this month and what it spent; opening an account shows its limits with
  how much is used, its tokens per day for the last 30 days, and its use per
  model. People see their tightest limit under the chat list. Database
  schema v14.

- **A price for every AI model.** Settings → Prices lists each provider's
  models with their input, output, cached-input and cache-write prices and
  where each comes from: a price set there, the provider's own model list
  (OpenCode, OpenRouter, Vercel; asked again every day and on "Update
  prices"), or a built-in list of 119 models and 53 name patterns taken from
  9router's price table, with Anthropic's published prices for Claude.
  Local providers (Ollama, LM Studio, vLLM, llama.cpp) are free unless
  priced. Input read back from a provider's prompt cache is now counted
  apart and billed at its own, lower price, so spending limits match what
  providers charge. Prices moved out of the provider form. Database schema
  v15.
- **Peak-hour and long-prompt prices.** Where a provider's list prices a
  model higher at certain times (OpenCode's peak hours, e.g. twice the price
  on weekdays 01:00–04:00 and 06:00–10:00 UTC, or from a date on) or for
  long prompts (e.g. above 200K input tokens), usage is counted at the price
  that applied when the reply was written. Settings → Prices shows these
  rules under each model.
- **Sign in with your ChatGPT plan (Codex).** An administrator can add
  ChatGPT Codex by signing in with their own ChatGPT plan instead of an API
  key, the way 9router and OpenCode do it: "Continue with ChatGPT" opens
  OpenAI's sign-in (the Codex CLI's OAuth client, with PKCE), then the
  address the browser lands on (`http://localhost:1455/auth/callback?…`) is
  pasted back into RAST. Only the account that signed in can chat with it,
  since a plan is one person's. Replies count toward the plan's Codex
  limits, not toward RAST's spending (priced "In your plan"). RAST
  refreshes the sign-in itself, one refresh at a time, and the tokens are
  stored encrypted and never shown. Using a plan outside OpenAI's own apps
  is not officially supported, and the dialog says so. Database schema v16.
- **Sign in with your other subscription plans.** The plan sign-in started
  with ChatGPT Codex now covers Claude Pro/Max, Grok (X Premium), GitHub
  Copilot, Google Antigravity, Gemini CLI, Qwen Chat, iFlow and Kimi: add one
  by signing in with your own account instead of a key, the way 9router,
  OpenCode and the providers' own CLIs do it. Google Antigravity follows the current
  Antigravity CLI's wire (its `aicode` scope and user agent); when Google
  answers only its shared consumer project (`aicode-consumers`), which
  generation refuses, the sign-in onboards again and falls back to a stable
  per-account project id — older sign-ins that stored the shared project
  repair themselves before the next request. Its chat traffic omits
  `requestType` (Google answers a request naming `agent` with a false
  `429 RESOURCE_EXHAUSTED`), sends no `x-goog-user-project` quota header
  (Google validates it as a real Cloud project, which Antigravity's consumer
  project is not), and signing in again re-reads the account's model list
  instead of keeping the built-in fallback. A browser flow opens the
  provider's page (PKCE, a checked state) and takes back the address the
  browser ends on; GitHub Copilot, Qwen and Kimi instead show a code to type
  on the provider's site, and RAST polls for the tokens. Claude can also
  import the Claude Code login already on the server instead of a browser
  round trip. Only the account that signed in can chat with the provider,
  administrators included, and replies count toward that plan's limits
  rather than RAST's spending (priced "In your plan"). Tokens are stored
  encrypted, never shown, and refreshed by RAST ahead of expiry, one refresh
  at a time. Settings → Providers shows who is signed in and the plan, with
  Sign out (the provider and its models stay for the next sign-in) and, for
  Claude, Import from Claude Code. Each provider's dialog says where it
  draws the line on using a plan outside its own apps. Antigravity, Gemini CLI
  and iFlow read their OAuth application client from the server's environment
  (`RAST_ANTIGRAVITY_CLIENT_*`, `RAST_GEMINI_CLI_CLIENT_*`, `RAST_IFLOW_CLIENT_*`,
  see docs/CONFIGURATION.md), so no credential is kept in the repository and a
  deployment can use its own OAuth client. Database schema unchanged (the
  sign-in was already stored with each provider).
- **Apps as App Center packages.** App Center can install a desktop app
  from the official catalog as an `app` package: its window, and optionally
  its own server program, which RAST starts, restarts if it stops (1 s up to
  60 s apart) and updates with the package. Requests to the app's API pass
  RAST's sign-in, CSRF and access checks first and reach the app with the
  signed-in account (never cookies); the app asks RAST for accounts, groups,
  live events, the activity log, File Station and commands through a
  versioned host API on its own socket. Its window loads from the package and
  uses RAST's dialogs, icons and live updates (window SDK v1). See
  docs/APP-PACKAGES.md. Database schema v20 (Package Center's table holds
  app packages).
- **AI Agent as its own program** (`rast-ai-agent`), ready to ship as the
  App Center package `ai-agent` so AI Agent updates without a RAST update.
  Installed, it takes over `/api/ai` and AI Agent's window, and on its first
  start takes AI Agent's data from RAST (dump and restore: chats, messages,
  usage, providers with their keys sealed again under the app's own key,
  agents, skills, limits, search settings and chat files); RAST keeps its
  copy. It keeps its own database (`agent.db`) and forgets the chats of
  removed accounts. Until the package is installed, AI Agent runs inside RAST
  as before.

- **The catalog tool lists app packages.** `rast catalog` finds AI Agent's
  releases (`ai-agent-v<version>` in RAST's repository, built for x86_64 and
  aarch64 by the new `ai-agent` workflow with build-provenance attestations),
  checks their SHA-256 against the release's SHA256SUMS, the GitHub asset
  digest and the attestation, checks the window files and runs the server
  program's `--version` on each architecture, and writes `app` manifests
  (with the package's own minimum RAST version) into the signed catalog.

### Changed

- **Artifacts in AI Agent.** When an agent writes something to keep (a web
  page or small app, an SVG picture, a document, a script), it opens in a
  panel beside the chat with Preview and Code, Copy, Download and (pages)
  Open in a new tab; asking for a change adds a new version, and the arrows
  go back to earlier ones. The chat shows a card for each; a click opens it
  again, and the open artifact comes back after a reload. Pages and
  pictures run sandboxed: their scripts run, without RAST's session, API or
  other network (only a few public script libraries). Narrow windows show
  the panel over the chat. Showing an artifact never asks first. Database
  schema unchanged.
- **Full screen.** A button at the bottom right of the taskbar (next to the
  theme switch) shows the whole desktop full screen and back; so do
  Ctrl+Shift+F (⌘⇧F on a Mac), "Full screen" in the desktop and taskbar
  right-click menus, and Esc leaves it. Hidden in browsers without full
  screen (iPhone).
- **AI Agent has a web browser.** Agents can open pages that need
  JavaScript, click, type into forms, scroll and go back, in a Chrome that
  belongs to the chat; each step shows a screenshot of the page in its card
  (click it for full size) and gives the model the page as text with what
  it can click or type into. It asks first like the other tools, and
  "Allow files and the web" and "Allow everything" include it. Chrome runs
  boxed in as an account without privileges, with only the public web
  within reach (this server and private networks are refused), and closes
  after 10 idle minutes or with its chat. Needs Google Chrome (Linux .deb)
  on the server and Terminal turned on; Settings → Tools says which.
- **AI Agent chats can be pinned.** "Pin to top" in a chat's menu (right
  click in the list, or the chat's ⋯ menu) keeps it in a Pinned group at the
  top of the list; Unpin sends it back to its day. Pinning leaves the chat's
  place in time as it is. Database schema v19.
- **AI Agent's chat list is divided by time:** Today, Yesterday, Previous 7
  days, Previous 30 days, then each earlier month of this year and each
  earlier year. Typing while the AI Agent window is in front writes in the
  message box, as in chat apps (keys in other fields and shortcuts stay
  where they are).
- **AI Agent takes files with messages.** Add images (PNG, JPEG, GIF, WebP),
  PDFs and text files (notes, code, CSV, JSON, logs) with the paperclip in
  the message box, by dropping them on the chat or by pasting a picture;
  they upload at once and wait above the text as chips (a picture shows its
  thumbnail, a file it cannot read says so). Models see images and PDFs as
  they are (Anthropic, OpenAI-compatible, Responses and Gemini each in their
  own format) and text files as their text. Sent messages show pictures and
  file chips that download. Up to 10 files of 10 MiB each per message and
  500 MiB per account; files live under `<data_dir>/ai-files` and go with
  their chat; files added but never sent go after a day. Database schema
  v18.
- **AI Agent shows what replies cost.** Each reply shows its estimated cost
  at the model's API price beside its tokens, the chat's header adds up its
  tokens and cost. Settings → Usage shows everyone together (today, this
  week, this month, a bar per day and each model, with estimated and counted
  cost), then each account with its estimated cost; a row opens the
  account's own days and models. Signed-in plans are estimated at what the
  same tokens would cost with a key, while spending limits still count them
  as free. Database schema v17.
- **AI Agent shows what a reply is doing.** While a reply is being written, a
  line under it says "Thinking", "Writing" or "Reading the results" with a
  timer that counts up, so a model that thinks for a while (Codex on Max)
  no longer looks stuck behind a lone cursor. Streamed thinking shows its
  time too, and a finished reply shows how long it took beside its tokens.
- **AI Agent's chat list** hides and shows with the button at its top (the
  chat gets the whole window; the header's button brings it back). In a
  narrow window it slides over the chat and closes again with its button,
  a click beside it or Escape; before, it could open but not close.
- **AI Agent's new look.** A new chat greets you with the agent's avatar and
  a few ideas to start from; the agent or model is a chip in the message box
  ("Asks before acting" beside it); replies show who wrote them; tool calls
  read as steps; thinking shows as a pill. Settings tiles show what is
  connected at a glance, providers are cards with their mark, and adding one
  starts from a searchable picker grouped by kind, then asks only for what
  that provider needs (a key with a link to get one; the address under
  Advanced), loads its models as soon as the key is in and lets you pick them
  as chips.
- **AI Agent shows each provider's logo** (from Lobe Icons, MIT) instead of
  its initials; custom endpoints and llama.cpp keep initials.
- **AI Agent's chat scrolls better.** It follows a reply as it streams only
  while you are at the end; scroll up to read and it stays put, with a
  button (marked when more came in) to go back down. A chat always opens at
  its latest message (it no longer takes the window's saved scroll position
  from another page), parts of a reply that are done stop redrawing while
  the rest streams (so clicks and selections there work), text fades under
  the header instead of being cut, and turns sit closer together.
- **An app's dialogs open in its own window**, as on other systems, instead
  of dimming the whole desktop: they cover only that window's content, move
  with it, and close when it closes. The title bar still moves, minimizes and
  closes the window, and every other window, the taskbar and the start menu
  stay usable meanwhile. Clicking the window's dimmed content draws
  attention to its dialog instead of closing it. Desktop dialogs (Sign out,
  Personalize, keyboard shortcuts) still cover the desktop.

## [0.9.16] - 2026-11-26

### Added

- **Sign out asks the same way on every device.** "Sign out?" now stays
  open like the other confirmations: it comes back after a reload or in a
  new tab and shows live on the account's other devices. Confirming signs
  out the device you confirm on (the others stay signed in) and closes it
  everywhere else; cancelling anywhere closes it everywhere. Signing in
  again never starts with it, also after a session ran out while it was
  open. Its message no longer says text in dialogs is lost (they have been
  kept since 0.9.14).

## [0.9.15] - 2026-11-26

### Added

- **Confirmations stay open too.** Move to recycle bin, Delete permanently,
  Empty recycle bin, Delete backup archive, Close this shell?, App Center's
  Uninstall, Remove, Make default and Use the system version, Delete
  consumer, Disable account, Revoke session, Revoke all sessions (its
  Active sessions list comes back under it), Delete shared folder, Reset
  appearance and Delete wallpaper in Control Panel, and Docker's Delete
  container, image and volume, Clean up images, Redeploy app and Manage as
  RAST app now come back after a reload or on another device, with the text
  typed in them (such as DELETE), and show live on the account's other
  devices. They never act by themselves: only a click does; answering on
  one device closes them on the others without running anything again; and
  after a reload one opens again only while what it is about is still there.
  Not kept: Sign out and Sign out other sessions (on another device they
  would mean that device) and the Personalize panel's reset (not a window).

### Fixed

- Escape in a dialog opened over another dialog closed both; it closes the
  top one only.

## [0.9.14] - 2026-11-26

### Added

- **Dialogs stay open with what you typed in them.** A dialog open in a
  window now comes back after a reload, in a new tab or on another device,
  with the text typed into it, and shows (and closes) live on the account's
  other open devices: File Station's New folder and Rename; Control Panel's
  Add user, Edit user, Create or edit group and New or edit shared folder;
  Backup Center's Create backup and Backup schedule; App Center's Install
  from GitHub and consumer editor; Docker's Pull image, Deploy application
  and Run (with the variable and volume rows you added). Passwords are
  never kept. Confirmations ("Delete …?") are not kept on purpose, so they
  never pop up on another device; neither is the rename prompt of an upload
  (the upload itself stops on a reload).

## [0.9.13] - 2026-11-26

### Added

- **Scroll positions and typed text follow the windows.** What a window
  shows is now kept with it: how far its lists and pages are scrolled, and
  text typed into its boxes and not saved yet (a search, a name, a note).
  Both come back after a reload, in a new tab or on another device, and
  follow live on the account's other open devices, within about a second.
  A phone or a screen of another width scrolls about as far down. Text in a
  box someone is typing in on a device is never replaced from another one.
  Passwords, one-time codes and card numbers are never saved or sent, and
  neither is the Terminal (its shell already keeps everything). Text typed
  in a pop-up dialog is still lost when the page reloads, since the dialog
  closes. Going back to 0.9.12 or older opens an empty desktop once (the
  older version cannot read the new session); nothing else changes.

## [0.9.12] - 2026-11-26

### Added

- **Windows stay in sync live between your devices.** With RAST open on
  several devices or tabs at once, each one shows a change made on another
  within about a second: windows that open or close, move, resize, get
  minimized, maximized or snapped, come to the front, and apps that go to
  another folder, tab or page. A smaller screen fits the windows on it
  without moving them on a larger one. A device that was asleep or offline
  catches up when it reconnects. When two devices change something at the
  same moment, the later change wins on all of them. Loading the desktop no
  longer saves the windows again when nothing changed.

## [0.9.11] - 2026-11-26

### Added

- **Windows stay open across reloads, tabs and devices.** The desktop keeps
  each account's open windows on the server. Reloading the page, closing the
  tab, opening a new one or signing in on another device brings back the
  same windows: the same apps, where they were, their size, whether they were
  minimized, maximized or snapped, which one was in front, and where each app
  was. File Station reopens in its folder or the Recycle bin, Control Panel on
  its tab, App Center on its list or package page, and Docker on its list or
  container page. Terminal shells were already kept by the server and
  reconnect. Phones show the windows full screen without changing their
  places on the desktop. Signing out keeps the windows for the next sign-in.
  This adds migration `0010` (schema v10), which an older binary cannot
  reverse: going back to 0.9.10 or older needs the database backup that
  `rast update` takes before migrating.

### Fixed

- **Phones show the window you switch to.** With two or more apps open on a
  phone, switching to one of them could leave the screen empty: only the
  first window in the page could be shown.

## [0.9.10] - 2026-11-26

### Fixed

- **App Center lists the runtimes the server actually runs.** When the
  database was restored from an older backup, or RAST was rolled back, App
  Center lost track of runtimes installed after that point. Their files stayed
  in place and the terminal kept using them. So Python offered an update to
  the version already running, and Rust showed Install although `rustc`
  worked. Now, when RAST starts and after each catalog check, App Center
  records such versions again. It does this only when their files match the
  signed catalog exactly and pass their version checks. The version a terminal
  runs becomes the default again. Recovered versions show as installed by
  "App Center (recovered)" and are recorded in Activity Logs
  (`package.recover`).

## [0.9.9] - 2026-11-26

### Fixed

- **Flutter installs from App Center.** App Center gave every unpacked file
  the time of the install instead of its time in the archive, so Flutter
  took its own tool for out of date and tried to rebuild it during the
  install check, which failed. Unpacked files now keep their archive times;
  this also lets Python use its precompiled `.pyc` files again instead of
  recompiling its standard library in memory on every start (for Python
  versions installed from now on).

## [0.9.8] - 2026-11-26

### Added

- **Thirteen more runtimes in App Center**, each installable, updatable and
  removable like Python, Go, Node.js and PHP, with their logos:
  **Rust** (rustc, cargo, rustfmt, clippy), **Java** (Eclipse Temurin JDK 8,
  11, 17, 21, 25 and 27), **Kotlin**, **Gradle**, **Maven**, **C/C++**
  (Clang/LLVM with clang++, lld and lldb), **CMake**, **Zig**, **C#/.NET
  SDK**, **Bun**, **Deno**, **Flutter** (with Dart) and **Composer**. They
  come from the signed catalog, every download checked against its
  publisher's checksums and signatures, and run in terminals (root shells and
  sandboxes) through App Center's command links like the other runtimes.
  Already-installed copies (from apt or by hand) are detected and offered an
  update. Note that Clang/LLVM takes about 12 GB once unpacked.
- **Flutter runs from the shared, read-only install.** Flutter writes into its
  own folder on every start, so each user runs it from a mirror in
  `~/.cache/rast-sdk` (real folders, links to the shared files, copies of the
  small files Flutter rewrites; about 80 MB), built on first use and rebuilt
  after an update. Manifests can ask for this with `runtime.mirror`.
- Sandbox shells now include the C toolchain (`build-essential`,
  `pkg-config`): Rust, Clang and Go with cgo need the C library headers and
  a system linker to build programs.
- App Center understands the manifest features these need: several archives
  per download (Rust), `zip` and `tar.xz` archives, single-file `phar`
  packages (Composer), and `env`/`pathDirs` hints (JAVA_HOME,
  LD_LIBRARY_PATH) for the install checks. Package icons are shown on the
  cards.
- `rast package …` (validate, write and smoke-test a third-party
  `rast-package.json`) and `rast catalog …` (the official catalog's
  discover/verify/build/sign pipeline) commands, used by the
  rast-packages and rast-package-template repositories.

### Fixed

- **PHP can be installed and updated from App Center again.** The current PHP
  builds in the catalog use a manifest field 0.9.7 did not know, so App
  Center showed no PHP version at all.
- The Gradle install check failed on every server: Java ignores `HOME`, so
  Gradle tried to write to the service account's real home folder, which the
  check sandbox does not allow.
- Composer (and other phar tools) failed when started through App Center's
  command link ("Could not open input file"): the generated wrapper looked
  for the phar next to the link instead of next to itself.
- Sandbox shells could not run programs from `/tmp` (it was mounted
  `noexec`), which broke `go run` and similar tools. Sandboxes restart with
  the new settings on their next use.
- A failed install check now shows the program's own error line instead of
  only its first output line (often a banner).
- Catalog pipeline: the PHP builds for both processors were uploaded under
  one file name, so one replaced the other and publishing failed ("published
  bytes differ from the manifest"); and the PHP builder container got no
  GitHub token, so its downloads hit GitHub's rate limit (HTTP 403).

## [0.9.7] - 2026-11-26

### Added

- **Terminal for accounts that are not administrators, in their own
  sandbox.** Allow *Terminal* in a group's (or one account's) application
  rules and its members get shells in a Docker container of their own: only
  their home folder (at `/home/<name>`, files show up in File Station), Ubuntu
  tools (git, python3, nano, vim, tmux, …) and App Center's runtimes
  read-only, **no network**, no privileges, a read-only system, and limits of
  1 GB memory, 2 CPUs and 512 processes. Shells keep running across reloads
  like administrators' root shells. The first sandbox builds the image on the
  server (a few minutes; Terminal shows "Setting up Terminal"). The container
  is removed after 15 minutes without a shell or when the account loses
  access; the home folder stays. Administrators still get root shells. See
  [docs/TERMINAL.md](docs/TERMINAL.md).

### Security

- **File Station refuses special files** (pipes, sockets) when opening,
  downloading or copying, instead of waiting forever on a pipe.
- **Opening the first sandbox closes the storage folders** (`homes`,
  `shared`) to other accounts on the server (`0750`), since files made in a
  sandbox belong to the RAST service account.
- Every minute the server ends root shells of accounts that are no longer
  active administrators and sandbox shells of accounts that lost Terminal.

## [0.9.6] - 2026-11-26

### Added

- **Terminal: root shells on the server for administrators**, in the browser,
  with a tab per shell. Shells keep running when the window closes, the page
  reloads or the network drops; opening Terminal again shows them with their
  recent output. A shell opened in another window moves there (the first
  window can take it back); closing a tab ends the shell, and asks first when a
  program is still running in it. It is **off until the server owner runs
  `sudo rast terminal enable`** (which installs `rast-terminal.service`, a
  small root helper the web server reaches over a socket only its own account
  may use); `sudo rast terminal disable` removes it, and `rast doctor` shows
  it. Only administrators can open it: no group rule can grant it, and an
  administrator's shells end when the account becomes a user or is
  deactivated. Opening and closing shells is recorded in Activity Logs. See
  [docs/TERMINAL.md](docs/TERMINAL.md).

### Fixed

- **After an update the loading screen could use the previous version's
  start-up script for hours** (browsers and Cloudflare cached
  `/boot-splash.js`), so an uploaded wallpaper showed as a plain colour there
  after 0.9.5. The page now loads it under an address that changes with its
  contents.

## [0.9.5] - 2026-11-26

### Added

- **Tap ⌘ Cmd (Mac) or the Windows key (Windows) to open or close the start
  menu**, like on the computer's own desktop. It opens when the key is released
  without any other key, click or scroll in between, so shortcuts such as ⌘C,
  ⌘V or ⌘⇧4 no longer open it (until now it opened as soon as the key went
  down, on every such shortcut). The start button's tooltip, the start menu and
  *Keyboard shortcuts* show the key for your computer. Windows also opens its
  own Start menu for that key; a web page cannot prevent that outside full
  screen. Ctrl+Space keeps working everywhere.

### Changed

- **The sign-in screen and the loading screen show the last account's
  wallpaper** on this browser, also after signing out (like a lock screen), and
  uploaded wallpapers too: the browser keeps a reduced copy (JPEG, at most
  1920×1200), because an upload is only served to its owner. Until now signing
  out went back to the default wallpaper, and the sign-in screen always showed
  it. Anyone who uses that browser afterwards sees the wallpaper; the next
  account to sign in replaces it with its own.

## [0.9.4] - 2026-11-25

### Fixed

- **Desktop widgets and icons no longer cover each other** when the browser
  window gets smaller (or the Scale bigger). Icons keep their places; a widget
  whose place is taken moves to the nearest free spot and goes back when there
  is room again. If there is no free space at all it is hidden until there is,
  and the Widgets dialog says so ("No room").
- **Dragging never drops a widget or an icon on top of another.** A dragged
  widget lands in the nearest free spot (a dashed outline shows where while
  dragging); an icon dragged onto a widget lands in the nearest free cell. Newly
  added widgets and apps also go to free space, and adding a widget when there
  is none explains how to make room.
- **The loading screen shows your own wallpaper** instead of the default one.
  The browser keeps a small copy of the signed-in account's saved wallpaper
  (updated whenever the server confirms it, removed on sign-out) and a tiny
  script in the page applies it before the app loads. The first load after
  updating still shows the default once.

## [0.9.3] - 2026-11-25

### Added

- **Display settings: a desktop resolution and scale like a real OS.** Browser
  zoom (50–150 % and beyond) no longer changes the desktop's layout: the
  desktop's resolution is the browser window in device pixels, so it follows
  the window when it is resized (like Synology DSM) but not when the page is
  zoomed. Choose a **Scale** (75–300 %) under right-click on the desktop →
  *Display settings…* or Start → *Display settings…*; it applies at once and is
  kept per device and screen. The first scale on each screen is what the page
  looked like until now, so nothing changes until you pick another one.

### Changed

- The shell's breakpoints (phone layout, taskbar, sign-in) follow the desktop's
  size instead of the browser viewport, and pointer positions are converted to
  desktop pixels, so dragging windows, icons and widgets and opening menus stay
  under the pointer at any zoom or scale.

### Known limitations

- Mouse selection in the Docker container terminal (xterm.js) can be offset
  when the scale differs from the screen's own (or the page is zoomed);
  keyboard input is unaffected.
- Firefox changes `screen.width` with page zoom, so there the layout still
  follows browser zoom as before.

## [0.9.2] - 2026-11-25

RAST continues from 0.9.1. The 0.10.0–0.18.3 line (Linux desktop apps, roles,
Terminal, the root file system in File Station and the rest) is withdrawn: its
code is no longer on `main` and its tags and releases were deleted, so version
numbers from 0.10.0 on will be used again for new work. The code is 0.9.1
(commit `365f0a0`) plus the security update below.

### Security

- `url` 2.5.9 (with `form_urlencoded` 1.2.3) fixes RUSTSEC-2026-0592, a stack
  overflow in `Url::origin()` on nested `blob:` URLs.

### Upgrade notes

- **Only update from 0.9.x.** The database schema stays at v9. A server that
  ran 0.10.0 or later (schema v10 or newer) refuses to start with
  `migration N was previously applied but is missing`. Stop `rast.service` and
  restore a backup made before 0.10.0 first
  (`sudo -u rast rast restore --from <archive> --yes`). Anything created after
  that backup is lost, so take a fresh backup before restoring.
- `/etc/rast/rast.toml` must only contain 0.9.x keys. The configuration rejects
  unknown keys, so `native_*`, `linux_*` and `terminal_*` settings stop the
  server from starting. Restore the configuration from the same backup.
- The update does not remove what Linux apps left on such a host:
  `rast-native.service`, `rast-linux.slice`, `/etc/tmpfiles.d/rast-native.conf`,
  the `inet rast_native` nftables table, the `rast-u<id>` accounts,
  `/var/lib/rast/linux-apps`, `/var/lib/rast/linux-users` and the
  `rast-linux*` Docker images. Remove them by hand.

## [0.9.1] - 2026-11-12

Fixes "Could not list images" after updating to 0.9.0: `rast update` now
restarts the Docker helper too and RAST reports a helper that runs an older
version. Also a preview of RAST on macOS (built from source; the release
binaries stay Linux-only) and a symlink fix for aarch64 Linux. No database
migration (schema stays v9).

### Added

- **macOS preview.** RAST builds and runs on Apple Silicon Macs from source.
  `scripts/run-local.sh` starts it as your user, with everything in one
  folder and the web desktop on `127.0.0.1` only. On the first run it prints a
  setup token. With Docker Desktop running, the Docker app works too. CI now
  lints, tests and starts RAST on macOS (see docs/COMPATIBILITY.md).

### Changed

- Package version checks need Linux (seccomp and Landlock). On other systems
  RAST refuses to run them instead of running package code unconfined, so the
  App Center installs no packages there.

### Fixed

- **Docker: "Could not list images" after updating to 0.9.0.** `rast update`
  restarted only `rast.service`, so the Docker helper (`rast-worker.service`)
  kept running the old binary. That binary did not know the image and volume
  actions and answered with a reply the server could not match ("worker
  response id does not match the request"). The updater now restarts the
  helper too. The helper reports its RAST version: `rast doctor` and the
  Docker app say when it needs a restart. A request the helper cannot read
  now gets a reason instead of the id error.
- On aarch64 Linux, File Station now refuses symlinks when it opens a file
  (downloads, copies, wallpapers). The `O_NOFOLLOW` value was hard-coded for
  x86_64, and on aarch64 that value means `O_LARGEFILE`. The inode check after
  opening already stopped symlink swaps there.

## [0.9.0] - 2026-11-12

Docker works like Docker Desktop: every container with logs, configuration,
live usage and a terminal; images (pull, run, clean up) and volumes. Package
Center is now App Center and Container Manager is now Docker. No database
migration (schema stays v9).

### Added

- **Docker works like Docker Desktop.** A sidebar with Containers, Images and
  Volumes. Containers lists every container on the server, grouped by Compose
  project (RAST apps first), with status, CPU, memory, port links and
  start/stop/restart. Each container has a page with live logs (search, follow,
  stderr marked), its configuration (environment values hidden until shown)
  and live usage charts.
- Images: list with size and usage, pull from Docker Hub or a registry (runs as
  a background job), delete unused images, and clean up untagged ones.
- **Run an image.** The Run button on an image opens a short form: name, the
  ports to publish (prefilled with free host ports), volumes for the image's
  data folders and environment variables. RAST turns it into a Compose file
  and runs it as a normal app, so it can be stopped, redeployed and backed up.
  Environment values stay out of the Compose file (secrets stay encrypted).
- Volumes: list with the containers using each one; delete unused volumes
  after typing the name.
- **Terminal into containers.** A Terminal tab on the container page opens a
  shell (bash, or sh) in the running container, with colours, resizing,
  Ctrl+C and copy (Ctrl+Shift+C). Terminals are refused for containers that
  would give access to the server itself (privileged, host processes or
  network, devices, extra capabilities, system folders or the Docker socket
  mounted), and the page says why. Openings are audited; signing out closes
  open terminals, and a terminal idle for 60 minutes closes itself.
- Containers RAST does not manage can be deleted (type the name to confirm;
  their volumes always stay) or turned into a RAST app from their menu.
  Containers and volumes of a RAST app stay managed through the app.
- New admin-only endpoints under `/api/docker/containers/{id}` (including the
  `/terminal` WebSocket), `/api/docker/images*`, `/api/docker/volumes*` and
  `/api/docker/stats`, backed by new whitelisted worker operations; every
  change is audited.

### Changed

- Package Center is now called **App Center**, and Container Manager is now
  called **Docker**. Only the displayed names change: app ids (`packages`,
  `applications`), API paths, group rules, desktop layouts and pins stay.
- Starting, stopping and restarting a RAST app no longer asks for
  confirmation (like containers); redeploy and delete still do.

## [0.8.0] - 2026-11-12

Movable and removable desktop icons, a new Applications folder, and RAST's
own apps in Package Center (Container Manager and Backup Center can be
uninstalled). Database migration to schema v9.

### Added

- **Movable desktop icons.** Drag an icon to any spot on the desktop; it
  snaps to a grid, and dropping it on another icon swaps the two. Drop an icon
  on the taskbar to pin it. Alt+arrow keys move the selected icon one cell.
- **Remove from desktop.** Right-click an icon (or press Delete) to take it
  off the desktop, with Undo. The desktop menu has **Reset icon layout**.
  Each account keeps its own layout (`desktopIcons` in `/api/appearance`).
- **Applications folder.** A new desktop app, **Applications**, lists every
  app the account may open, with search. Drag an app from it to the desktop
  or taskbar, or use its menu to add or remove the desktop icon and taskbar
  pin.
- **Apps in Package Center.** Package Center lists RAST's own apps next to
  the runtimes. Built-in apps (File Station, Control Panel, Package Center,
  Applications, Resource Monitor, Activity Logs) are always installed.
  Container Manager and Backup Center can be uninstalled and installed again
  (`POST /api/packages/apps/{id}/install`,
  `DELETE /api/packages/apps/{id}?confirm={id}`, audited as
  `package.app_install` / `package.app_uninstall`). Uninstalling hides the app
  and closes its API for every account, administrators included. Its data
  stays: containers keep running and scheduled backups keep their schedule.

### Changed

- The Docker app is now called **Container Manager**. Its app id
  (`applications`), API paths and group rules are unchanged.
- `GET /api/auth/me` reports `installed` for each app. An uninstalled app is
  hidden from the desktop, start menu and taskbar, and its open windows close.

### Migration

- Schema version 9 adds `user_appearance.desktop_icons`. An older binary
  refuses to start on this database; restore the pre-update backup to go back.

## [0.7.0] - 2026-11-12

Uninstall and Cancel in Package Center, optional system-wide defaults for
`sudo` and services, and Package Center management for granted groups. No
database migration (schema stays v8).

### Added

- Package Center: **Uninstall** on a package page removes every installed
  version and its commands (`DELETE /api/packages/{id}?confirm={id}`, audited
  as `package.uninstall`); the system's own runtime is used again.
- Package Center: **Cancel** next to the progress bar (tile and package page)
  stops an install or update while it downloads, extracts or runs its checks;
  nothing is changed. From "Moving into place" the install finishes.
- `packages_system_wide` (off by default): the official defaults are also
  linked into `/usr/local/bin`, so `sudo`, systemd services and scripts run
  the version chosen in Package Center, not only login shells. A root systemd
  path unit (`rast-packages-links.path`, installed by `sudo rast packages path
  sync`) keeps the links current; apt files are never changed and a manual
  install is moved aside and put back. New `rast packages path links`.

### Changed

- A group granted Package Center now manages packages (install, update,
  default, remove, uninstall, cancel, consumers) instead of only viewing;
  approving a new GitHub source stays administrator-only. Package job events
  reach every account allowed to open Package Center.

### Fixed

- Any RAST command or a restart reset the data directory to `0750`, so other
  users lost access to the Package Center runtimes until the next
  `rast packages path sync`.
- Queued package jobs showed no progress bar after a reload.

## [0.6.1] - 2026-11-12

A calmer Package Center, and the package catalog is checked after every
start. No database migration (schema stays v8).

### Changed

- Package Center has a calmer layout. Packages are shown as tiles: a large
  icon, the name, one version line and one button (**Install**, **Update**,
  or **Installed**). Clicking a tile opens the package page. The page has the
  status, one main button with a menu for the other actions, the
  description, an *Other information* grid and the versions on the server
  with **Make default** and **Remove**. Paths, checks, consumers and job
  history are folded away. Catalog, server and terminal PATH details moved
  to **Settings**. The refresh button in the toolbar checks for updates.
- When the catalog this server has lists no versions, Package Center says so
  and offers **Check for updates**, instead of showing packages without an
  install button.

### Fixed

- RAST checks the package catalog shortly after every start. Before, a
  restart (for example `rast update`) kept the cached catalog until the check
  interval (6 hours by default) ran out, so new versions did not appear.

## [0.6.0] - 2026-11-12

Package Center works with the runtimes the server already has and puts its
versions on the terminal PATH. No database migration (schema stays v8).
After updating from 0.5.0, run `sudo rast packages path sync` once: the 0.5.0
updater does not know this step (later updates run it themselves).

### Added

- Package Center lists the runtimes the server already has (for example PHP
  and Python from apt, or Node.js installed by hand) as installed *System*
  versions. It reads each version by running the command, confined, and names
  the apt package. When the signed catalog has a newer version of the same
  release line, the card offers **Update**. The update installs the new
  version next to the system one, which stays untouched, so services such as
  PHP-FPM keep working. **Use the system version** switches back.
- Package Center versions work in a terminal. `/etc/profile.d/rast-packages.sh`
  puts the default of each package first on every login shell's PATH, and the
  installed runtimes are readable by all users. The data directory gets only
  the traverse bit for others; the database, keys and backups stay private.
  Controlled by `packages_shell_path` (default on). `sudo rast packages path
  sync` applies it, and the installer and `rast update` run that command.
- The official catalog tracks Node.js 22 (maintenance LTS).

### Fixed

- A failed package catalog check is now logged and retried after 5, 10, 20,
  40… minutes (capped at the check interval) instead of waiting a full interval,
  so a catalog published after RAST started is picked up within minutes.

## [0.5.0] - 2026-11-11

Package Center: verified runtimes installed side by side. Upgrade with a
database backup: migration `0008` (schema v8) is not reversible by an older
binary. Package Center needs the signed catalog published by
[Enricko/rast-packages](https://github.com/Enricko/rast-packages); until it
exists the application reports that the catalog could not be verified. See
[docs/package-center-handoff.md](docs/package-center-handoff.md).

### Added

- **Package Center** (administrators; a group `allow` grant gives read-only
  access): install **Python, PHP CLI, Go and Node.js** from a signed catalog,
  several versions side by side under `<data_dir>/packages/runtimes/<id>/<version>/`,
  with a selectable RAST default (`runtimes/<id>/current` and shims in
  `packages/bin/`). RAST never changes the system `PATH` or the operating
  system's own runtimes.
- Staged installs: download over HTTPS from the catalog's allowed hosts, size
  and SHA-256 check, safe extraction (no absolute paths, `..`, devices or
  escaping links), version checks before and after the move; a failed install
  or update leaves the installed versions untouched.
- Updates install next to the current version and keep it for rollback
  (*Make default*). *New upstream version detected* (still being verified by
  the catalog workflow) is distinguished from *Update ready to install*.
  Automatic checks (`packages_check_interval_minutes`, default 6 h) plus
  *Check updates*; a failed check marks the catalog stale and keeps the last
  verified one.
- Catalog security: Ed25519 signature, anti-rollback by sequence (also for
  the cached copy), expiry (an expired catalog is refused and drives no
  installs); extra keys for your own mirror (`packages_catalog_keys`).
- Archive limits: GNU long-name/PAX records over 64 KiB are refused before
  they are read into memory, and downloads and extraction must leave 512 MiB
  of free disk space. Reinstalling a version keeps the old files until the new
  ones are recorded (restored after a crash); a failed *Make default* is
  rolled back.
- Consumers: record what uses a runtime, follow the default or pin a version;
  pinned and default versions cannot be removed; removal requires typing the
  version.
- **Install from GitHub**: inspect a repository or release link, review the
  preview, approve the source and install. Imports are pinned to the inspected
  release and digests, bound to one repository and publisher (checked again
  when the install starts and when it is recorded), cannot take an official
  package id or command name, and are validated like official packages.
  Importing needs a verified catalog and a kernel with Landlock. Starter:
  [Enricko/rast-package-template](https://github.com/Enricko/rast-package-template).
- Version checks run in a sandbox: own process group (killed on timeout and
  after exit), seccomp (no sockets, io_uring or ptrace), Landlock (read only
  the package and system libraries, write only a scratch home, no TCP), no
  core dumps, a file size limit. A third-party package still runs its author's
  code on the server; the import preview says so.
- Live job progress and live catalog/package updates in every open window;
  every action is audited (`package.*`).
- API: `/api/packages…` (see [docs/API.md](docs/API.md)); manifest schema
  [docs/rast-package.schema.json](docs/rast-package.schema.json).
- Configuration: `packages_catalog_url`, `packages_catalog_keys`,
  `packages_check_interval_minutes`, `packages_github_token`
  (`RAST_PACKAGES_*`).

### Fixed

- Relative times no longer read "0 min ago" between 45 and 59 seconds.

## [0.4.1] - 2026-11-11

Taskbar and widget defaults, and a complete Add user dialog. Upgrade with a
database backup: migration `0007` is not reversible by an older binary (see
"Upgrade and rollback").

### Added

- **Add user** sets up the whole account at once: username, display name,
  role, quota, initial password, whether the account is active, whether the
  password must be changed at the first sign-in (on by default), group
  membership (searchable picker), and direct shared-folder and application
  rules. Section headers count the selected groups and rules; choosing the
  Administrator role explains that administrators always have full access.
- `POST /api/users` accepts `active`, `mustChangePassword`, `groupIds`,
  `folderRules` and `appRules`. They are validated before anything is written
  and saved in the account's transaction, so an invalid choice creates no
  account and a failure never leaves a half-configured one.

### Changed

- **Taskbar**: pinned applications keep their place. Opening a pinned
  application shows its window in the pinned slot instead of moving it to the
  end; windows of unpinned applications follow the pins in opening order.
- **Taskbar pins are saved per account** (`taskbarPins` in
  `GET`/`PUT /api/appearance`) instead of per browser, so they follow the
  account to any browser and are no longer shared by accounts using the same
  browser. Every account starts with File Station, Resource Monitor and
  Control Panel pinned and can pin or unpin any application.
- **Default widgets**: accounts that never set up widgets see System Health and
  CPU & Memory (when they may use Resource Monitor). Changing or removing them
  saves the account's own layout; removing both is remembered.
- Widgets keep a small margin from the screen edges and the taskbar.
- Taskbar buttons show the application's name only ("Control Panel", not
  "Control Panel — Profile"); the full window title remains in the tooltip.

### Fixed

- A storage quota of 0 (unlimited) was rejected with "Must be greater than
  zero" in Add user, in Edit user (so an unlimited account's changes could not
  be saved) and in Settings → default quota, although each field says 0 means
  unlimited.
- The Add user and Edit user dialogs showed their fields in one column at any
  size; they now use two columns and stack only when the dialog is narrow.
  Rule selects are wide enough for "Read & Write".
- `rast update` reported `database migration failed: migration N was
  previously applied but is missing` after a successful update that added a
  migration: the previous binary opened the database with its own migrations
  to report the schema. It now reads the recorded schema version without
  migrating. (An update *from* 0.4.0 still runs the 0.4.0 updater and can show
  the message once; verify with `rast doctor`.)

### Upgrade and rollback

- Migration `0007_desktop_defaults.sql` adds `user_appearance.widgets_customized`
  (accounts that already saved widgets count as customised) and
  `user_appearance.taskbar_pins` (default `["files","monitor","controlpanel"]`).
  Pins previously kept in a browser's local storage are not imported.
- Migrations are forward-only: the 0.4.0 binary refuses to start on a
  schema-v7 database. Roll back by stopping the service, restoring the
  pre-upgrade database backup and then installing 0.4.0. See
  `docs/OPERATIONS.md`.

## [0.4.0] - 2026-11-11

Desktop reliability: live shared-folder updates across accounts, desktop
resource widgets, per-account appearance that cannot be overwritten, and
layouts that follow the window size. Upgrade with a database backup: migration
`0006` is not reversible by an older binary (see "Upgrade and rollback").

### Security

- **Private wallpapers** were cached by the browser for a year
  (`max-age=31536000, immutable`), so the next account signing in to the same
  browser could see the previous account's uploaded wallpaper. Uploads are now
  served `private, no-cache` and revalidated with the current session; other
  accounts get `404`.
- **Access-decision cache**: a decision read just before a policy change could
  be cached as current and keep a revoked grant working until the next change.
  Decisions now carry the policy generation observed before their rules were
  read.

### Added

- **Desktop widgets** (right-click the desktop → Widgets…): System Health,
  CPU & Memory, Storage and Network. They use the Resource Monitor data and
  access check, show loading/live/stale/unavailable/no-access/error states,
  can be dragged or moved with the arrow keys, and their layout is saved per
  account (`widgets` in `GET`/`PUT /api/appearance`).

### Fixed

- Shared-folder changes (upload, rename, move, copy, delete) now reach every
  account that can read the folder, including administrators, without a
  reload; the event stream survives server restarts (fresh cursor per
  connection) and restarts no longer hang on open streams.
- A failed appearance load, implicit saves, late responses after an account
  switch or concurrent partial saves could overwrite an account's theme,
  accent or wallpaper. Saves are now explicit and partial, scoped to the
  account and serialised on the server.
- Taskbar: labels were unreadable on hover (a pinned app took the page text
  colour) and the accent never reached the taskbar; it now follows the
  selected mode and accent in every state with themed tooltips.
- Appearance: disabled Save/Discard looked hovered; disabled buttons are now
  flat and neutral, Save is the primary action, and saving keeps focus.
- Narrow windows on wide screens kept desktop layouts (words broke into single
  letters, values were clipped). Window and dialog contents now respond to
  their own size; the Control Panel uses an icon rail in narrow windows.

### Upgrade and rollback

- Migration `0006_appearance_widgets.sql` adds `user_appearance.widgets`
  (JSON array, default `[]`); existing accounts start without widgets.
- Migrations are forward-only: the 0.3.0 binary refuses to start on a
  schema-v6 database. Roll back by stopping the service, restoring the
  pre-upgrade database backup and then installing 0.3.0. See
  `docs/OPERATIONS.md`.

## [0.3.0] - 2026-11-11

Security audit and hardening of the v0.2.0 access policy, plus usability work
for large installations. Upgrade with a database backup: migration `0005` is
not reversible by an older binary (see "Upgrade and rollback").

### Security

- **Backup Center**: archive downloads and the restore guide are
  administrator-only. A read-only Backup Center grant previously allowed
  downloading archives that contain the account database, the server master
  key and (with the users scope) every user's files. Read-only viewers now see
  status metadata only (`downloadable: false`); downloads are audited.
- **Applications**: read-only grants no longer receive environment values,
  container logs (REST or live stream), deployment-history details or Docker
  reasons with host paths; they get `envCount`/`secretCount` and status.
- **Shared-folder rules** reference the stable share id instead of the display
  name (migration `0005`). Renames no longer rewrite rules (the previous
  rewrite could silently drop a conflicting rule); deleting a share cascades.
- **No implicit owner access**: v0.2.0 granted full access to a shared
  folder's creator when no rule applied, so a demoted former administrator kept
  it. Access now comes only from rules or legacy memberships (as in v0.1.x).
- **Resource Monitor** container names/ids are limited to administrators and
  accounts allowed to use Applications (REST and live samples, re-evaluated per
  sample); overlay/container-runtime mounts are hidden from the disk list.
- **Live log streams** revalidate the session and administrator status before
  every poll and end on revocation, demotion or deactivation.
- **Forced password changes** are enforced by the server, not only the UI.
- **Release provenance**: binaries and `SHA256SUMS` carry GitHub/Sigstore
  build-provenance attestations, verified in the release workflow; both
  architectures are smoke-tested at runtime on native runners; the installer
  can enforce provenance with `--verify-attestation`.

### Added

- Paginated, server-searched member pickers that keep selections across
  searches and pages and show deactivated members for review/removal
  (`GET /api/groups/{id}/members`, `GET /api/users?active=`).
- Effective Access search, level filter and pagination with conflict
  explanations from the evaluator; group-deletion impact preview per member
  (`GET /api/groups/{id}/impact`).
- Clearer separation of Group Membership, Direct Overrides and Effective Access
  in the editors.

### Fixed

- Restore guide extracted user files into `/`; it now restores into the
  storage roots. `rast restore` and `rast serve` use a data-directory lock
  (`rast.lock`) instead of `systemctl is-active rast.service`, so a restore can
  never replace the database under a live server, and two servers cannot share
  a data directory.
- Failed saves (e.g. duplicate group name) were silently swallowed by the
  Control Panel save workflow; the server message now stays visible.
- Account search ignored one- and two-character queries.
- Effective Access labelled folders without any grant as "legacy membership".
- Text contrast: light `--text-faint` and disabled primary buttons were below
  WCAG AA; all shared tokens and control states now meet 4.5:1 for small text
  in light and dark themes with every accent preset.

### Upgrade and rollback

- Migration `0005_share_rule_ids.sql` rebuilds the two folder-rule tables keyed
  by share id. Effective permissions are identical before and after for every
  (account, folder); rules whose share no longer existed (they had no effect)
  are dropped and counted in `settings` (`migration.0005.orphaned_rules`,
  `migration.0005.conflicts`).
- Migrations are forward-only: an older binary refuses to start on a newer
  database. Roll back by stopping the service, restoring the pre-upgrade
  database backup and then installing the older binary. Binaries older than
  0.2.0 do not evaluate group rules at all, so rolling back below 0.2.0 widens
  access. See `docs/OPERATIONS.md`.

## [0.2.0] - 2026-11-11

NAS-style **Users & Groups** with an enforced access policy.

### Added

- Control Panel → **Users & Groups**: Users tab (search, group membership chips,
  direct overrides, Effective Access explanation) and Groups tab (create,
  search, edit, delete groups with General / Members / Shared Folders /
  Applications sections and a single save action). Deleting a group reports how
  many users and rules it affects and keeps users, shared folders and files.
- Group policy for shared folders (`Inherit`, `No Access`, `Read Only`,
  `Read & Write`) and applications (`Inherit`, `No Access`, `Allow`) for File
  Station, Applications, Resource Monitor, Backup Center, Activity Logs and
  Control Panel. Ten catalogued app ids; group grants for Applications/Backup are
  read-only, and management/deployment actions stay administrator-only.
- One permission evaluator used by API enforcement, storage, SSE filtering, the
  launcher permissions in `/api/auth/me` and the Effective Access view:
  explicit No Access wins, otherwise strongest grant, otherwise the legacy
  `share_members` ACL/owner fallback (so upgrades preserve effective access).
  Personal homes keep ownership rules; admins bypass folder policy.
- Per-user direct rules (explicit grant/deny) for conflict handling, provenance
  in Effective Access ("read through Project Viewers, write through Project
  Editors"), and live `group.changed`/`access.changed` events (open windows,
  launcher and sessions reauthorize without a refresh).
- Audit events for group/membership/rule changes and the last-active-admin
  safeguard now runs inside the same SQLite transaction as account/role
  changes.

### Changed

- File Station, search, previews, downloads and mutations now resolve shared
  folders through the evaluator; background copy/move/delete jobs re-check
  permissions when they start.
- Applications/Backup read endpoints accept administrators or read-only group
  grants; mutations remain admin-only.
- SSE subscriptions are filtered by the current application policy.

### Database

- Additive migration `0004_groups.sql` (new tables/indexes only); legacy ACL
  rows and appearance data are preserved. Production upgrades take a database
  backup before applying the migration.

## [0.1.8] - 2026-11-11

Follow-up layout polish from screenshot review.

### Fixed

- File Station footer item counter no longer truncates to “6 ite…” next to the
  pager (it keeps its intrinsic width).

## [0.1.7] - 2026-11-11

Follow-up polish found while capturing the release screenshots.

### Fixed

- **File Station toolbar and pagination layout regressed under the new form
  system.** The canonical `.input`/`.select` rules set `width: 100%`, which also
  captured toolbar search fields and the page-size selector: the search box
  wrapped onto its own row, view toggles dropped below it and the pager summary
  was squeezed to “3 ite…”. Toolbar-scoped fields now keep their intrinsic
  width, File Station search is a fixed flexible column and the pagination
  selector keeps its natural width. Same guard covers the logs/control-panel/
  user toolbars.
- **File Station footer counter was truncated** (“6 ite…”) next to the pager;
  the selection counter no longer shrinks below its content.
- **`rast version | head -n 1` could panic with a broken pipe** (exit 134) on
  slower release runners, failing the aarch64 release job. The banner is now
  written once and stdout errors are ignored, so shell pipelines are safe.

## [0.1.6] - 2026-11-11

A coherence and live-updates release: one control system, ten accent presets and
automatic synchronization for every window.

### Added

- **Ten accent presets** (Ocean Blue, Forest Green, Teal, Sage, Amber,
  Terracotta, Rose, Plum, Indigo, Graphite) with coordinated light/dark values,
  readable foregrounds, hover/pressed/focus/selection tokens and a small live
  preview. Available in Control Panel → Appearance and the desktop Personalize
  dialog; Ocean Blue is the default and settings persist per user.
- **Shared realtime layer**: one authenticated SSE connection per browser tab
  with sequence numbers, gap detection, heartbeats, exponential backoff with
  jitter, online/visibility/wake handling and `resync` snapshots. A
  subtle Live/Reconnecting/Offline indicator shows the real state and last
  successful update.
- **Live data everywhere**: File Station (own operations and external filesystem
  changes via a bounded watcher, quota/usage), Applications (deployment
  progress, container state, bounded live log stream), Resource Monitor,
  Backup Center (queued/running/completed/failed jobs and history), Activity
  Logs (new audit events), Control Panel (users, settings, shares, components)
  and the desktop (notifications, appearance).
- **Cross-session appearance sync**: changes saved in one session are applied in
  the user's other sessions; a session editing appearance gets a conflict
  notice instead of losing its draft.
- Server-side event authorization: scoped events (`user`, `admin`, `users`,
  broadcast), per-connection session revalidation (expiry, revocation,
  deactivation, role change), and no credentials in event URLs.

### Changed

- **One control system** (`styles/controls.css` + `styles/tokens.css`): shared
  default/hover/pressed/selected/focus-visible/disabled/loading states for
  buttons, icon buttons, window controls, segmented controls, inputs, selects,
  checkboxes, radios, switches, uploads, tabs, menus, context menus, tables,
  dialogs, toasts, tooltips, scrollbars and chart accents.
- **Neutral semantic light/dark palette** with solid application surfaces,
  readable text over any wallpaper, thin borders, restrained accents and soft
  shadows. Main surfaces stay neutral; status colours keep their meaning.
- **Appearance save workflow**: Save is disabled with “All changes saved” when
  the form is clean, enabled when dirty, shows Saving… and Saved states, inline
  validation and a retry path on request failure. Preview applies instantly to
  every open window; Cancel restores the saved appearance.
- Routine Refresh buttons were removed where realtime synchronization replaced
  them (File Station, Backup Center, Activity Logs, storage/components tabs);
  contextual Retry/Reconnect remains for genuine failures.
- Resource Monitor continues to use one shared backend sampler (default ~5 s);
  live updates add one SSE connection per tab instead of polling loops per menu.

### Fixed

- **Theme mode buttons no longer use browser-default styling.** The old
  hand-built Light/Dark/System buttons lacked the shared `.segment` class, so
  the browser painted its default `2px outset` border and grey fill. The mode
  and accent selectors now use the shared accessible segmented control and
  swatch components; a defensive reset prevents any unclassed button in a
  segmented group from leaking UA styles.
- Unselected theme/accent options are no longer styled as disabled; selected
  state is communicated by accent surface plus `aria-checked`.
- Legacy pastel/blue-tinted hardcoded control colours were replaced with
  semantic tokens across shell and applications, including Control Panel
  navigation, menus, tables, toasts and overlays.
- `appearance.changed` events update the user's other sessions, and audit
  events are published for authorized subscribers only.

## [0.1.5] - 2026-11-10

Appearance polish found while verifying v0.1.4 on a live deployment.

### Fixed

- **A freshly uploaded wallpaper did not appear in the Personalize dialog until
  it was reopened.** The editor refreshed its draft copy of the wallpaper list
  separately from the shared appearance service, so only the built-in gallery
  updated. The upload list now merges the service result immediately, so the new
  thumbnail is selectable (and previewed) at once.

## [0.1.4] - 2026-11-10

A visual and personalisation release: the desktop now follows a calm,
NAS-inspired visual language and every account can choose its own wallpaper and
theme, stored on the server.

### Added

- **Neutral NAS-inspired visual theme.** White windows and panels, `#F5F6F8`
  toolbars, `#DDE1E6` borders, dark neutral text (`#27313D` / `#657180`) and a
  single blue accent (`#2785D8`). The charcoal taskbar (`#303740`) keeps the
  desktop readable on any wallpaper; the light theme is now the default and the
  dark theme uses matching neutral charcoal surfaces. Oversized glows,
  decorative gradients, heavy blur and the background grid pattern are gone.
- **Original bundled nature wallpapers.** Alpine Dawn, Forest Mist, Coastal
  Calm and Desert Dusk (1920×1080 JPEG, CC0-1.0, generated for the project; see
  [docs/WALLPAPERS.md](docs/WALLPAPERS.md)).
- **Per-user appearance settings stored in SQLite.** Wallpaper source (bundled
  scene, solid colour or private upload), fit (cover/contain/center), position,
  darkening overlay and theme are saved per account and survive restarts,
  sign-out/sign-in and browser changes. See `GET/PUT /api/appearance`.
- **Personalize dialog** (right-click the desktop → *Personalize…*, start menu,
  account menu or Control Panel → **Appearance**): live preview, Apply, Cancel
  and Reset to default, with the previous look restored when cancelling.
- **Private wallpaper uploads.** JPEG/PNG/WebP up to 10 MiB, validated by
  content (magic bytes + dimensions) and served only to the owner with
  immutable private caching; server-generated identifiers, per-user storage and
  ownership checks on read/delete. Limits: 20 images / 100 MiB per account.
- **Coloured application icons** with one consistent icon language: amber folder
  for File Station, blue grid for Applications, teal monitor, warm orange for
  Backup Center, slate gear for Control Panel and a document for Activity Logs.
- Documentation screenshots under `docs/screenshots/`.

### Changed

- Theme and wallpaper settings are consolidated into one server-backed
  appearance system; the previous browser-only wallpaper picker and the
  duplicate Appearance card in Profile are gone.
- Desktop icon labels wrap between words instead of truncating mid-word, and
  the "No applications open" card is smaller, calmer and no longer dominates
  the wallpaper.
- `GET /api/bootstrap` now reports whether the session cookie is valid, so a
  signed-out boot no longer probes a protected endpoint (and no longer logs a
  spurious 401 in the browser console).
- Additive database migration `0002_appearance.sql` (new tables only); existing
  installations upgrade automatically on start.

### Fixed

- Personalisation cache is cleared on sign-out and session expiry so a previous
  account's wallpaper never appears for the next user on a shared browser.

## [0.1.3] - 2026-11-10

Self-update fix found by running the real update flow on a live installation.

### Fixed

- **`rast update` failed with `downloaded binary is not executable`.** The
  release asset is downloaded to a temporary directory with mode `0644`; the
  version self-check and the atomic installation step then tried to execute it.
  The artifact is now made executable (`0755`) immediately after its checksum is
  verified, before it is probed or installed.

## [0.1.2] - 2026-11-10

Deployment fix found while verifying managed application deployment on a real
installation. No schema or API changes.

### Fixed

- **Managed applications could not be deployed when the privileged worker ran as
  its own service account.** The Applications API wrote `compose.yaml`/`.env`
  with owner-only permissions (`0600`) and the app directory `0700`, but the
  Docker worker runs as `rast-worker` (group `rast`) and therefore could not read
  the definitions; validation failed with `application '<slug>' has no
  compose.yaml`. Definitions are now written `0640` inside a `0750` directory so
  the worker can validate and deploy them without granting write access.
  (Deploying on the same account as the web server — the earlier verification
  setup — accidentally hid this.)

## [0.1.1] - 2026-11-10

Maintenance release: two production-deployment fixes found while verifying the
v0.1.0 installation on a real host. No schema, API or data changes.

### Fixed

- **`rast update` ownership of pre-update backups.** Because the update command
  runs as root, the database snapshot (and any SQLite sidecar files it touched)
  could end up owned by root inside the service data directory. They are now
  handed back to the account that owns the data directory, so retention pruning
  and later writes by `rast.service` keep working.
- **`rast doctor` false alarms on a healthy installation.** The listen-address
  check reported a failure when the running service legitimately held the port,
  and the Docker check probed the unprivileged Docker CLI instead of the
  privileged `rast-worker.service`/socket that the web server actually uses.
  Both checks now describe the real state (and `doctor` exits 0 on a healthy
  deployment).

## [0.1.0] - 2026-11-10

Initial public release. RAST replaces a pile of ad-hoc scripts and web tools
with one self-hosted binary: a desktop-like web UI, a REST API, a CLI and
hardened systemd units for a home or small-office Linux server. Includes the
File Station, Applications (Docker Compose), Resource Monitor, Control Panel,
Backup Center and Activity Logs apps, all backed by the same SQLite database
and embedded frontend — no runtime Node.js, database server or external web
server required.

### Added

- **Single binary distribution.** Axum HTTP server, SQLite metadata store and
  the built frontend (TypeScript + Vite, embedded via `rust-embed` with a strict
  CSP) in one `rast` executable for Linux x86_64 and aarch64, plus hardened
  `rast.service` and `rast-worker.service` systemd units.
- **CLI**: `rast serve [--bind]`, `rast status [--json]`, `rast doctor`,
  `rast user create-admin`, `rast user list`, `rast user reset-password`,
  `rast setup-token`, `rast backup [--scope …] [--out DIR] [--note TEXT]`,
  `rast restore --from FILE [--dry-run] [--yes]`, `rast update [--version X]
  [--check]`, `rast version`, and the internal `rast worker`.
- **Authentication and accounts**: Argon2id password hashing (19 MiB, 2
  iterations, 1 lane), password policy (minimum 10 characters), opaque
  server-side sessions stored only as SHA-256 hashes with sliding expiry and a
  30-day absolute cap, per-session revocation and "sign out everywhere", CSRF
  tokens bound to the session, `HttpOnly`/`SameSite=Lax` cookies with automatic
  `Secure` when `public_url` is HTTPS, login rate limiting (per IP and per
  account), persistent lockout after repeated failures, no default credentials
  and no public registration. First administrator via CLI or a one-shot
  `rast setup-token` (60 minutes, single use).
- **File Station**: home and shared-folder roots with breadcrumbs, list/grid
  views, sorting, pagination and bounded search; streaming uploads (single
  request and resumable chunked upload via init/chunk/complete) and streaming
  downloads with `Range` support; basic operations (mkdir, rename, copy, move,
  delete); sandboxed previews for images, text and PDF with a restrictive CSP;
  transactional quota accounting (`used`/`reserved` bytes per user, `0` =
  unlimited); recycle bin with restore, permanent delete and empty; shared
  folders with per-user `read`/`write`/`admin` ACLs; usage statistics; every
  mutation audited.
- **Applications (Docker Compose)**: deploy, start, stop, restart, redeploy,
  inspect logs and deployment history for managed apps; compose validation
  (bind mounts restricted to the app data directory, host namespaces, devices
  and privileged mode refused) and encrypted per-app environment secrets that
  are masked in API responses; detection of unmanaged containers with an
  explicit import flow (never silently adopted); delete with a deliberate
  keep-data vs remove-volumes choice. All Docker access goes through
  `rast-worker.service` over a Unix socket; the web server never touches
  `/var/run/docker.sock` and the worker runs only whitelisted
  `docker`/`docker compose` operations with structured arguments, no shell, and
  per-operation timeouts.
- **Resource Monitor**: one process-wide sampler for CPU/load, memory/swap,
  uptime, disks, network throughput and (when Docker is available) container
  stats; bounded in-memory history; live updates over Server-Sent Events with
  stale/unavailable states instead of falling over.
- **Backup Center**: self-contained `.tar.gz` archives with a checksummed
  manifest and `db` (consistent `VACUUM INTO` snapshot), `config` (including
  `secret.key`), `users` and `apps` scopes; verification, download, deletion;
  hourly/daily/weekly schedules evaluated in the server's local timezone with
  configurable retention (default schedule disabled: daily 03:00, keep 7);
  integrity-checked restore that refuses to run while the service is active and
  keeps a pre-restore copy of the database.
- **Control Panel and Activity Logs**: profile, password change, active
  sessions, theme; user management with roles and quotas (with safety checks
  around the last administrator); shared-folder management; storage and
  component health; audit-log browsing with filters, pagination, row details
  and CSV export.
- **Web desktop**: window manager, taskbar, start menu, desktop icons, light
  and dark themes, keyboard navigation and accessibility labels, responsive
  mobile layout, toasts, session-expiry handling that preserves context;
  real-time updates over SSE without unbounded DOM growth.
- **Operations**: `rast update` verifies release `SHA256SUMS`, checks the
  downloaded binary version, takes a database backup, replaces the binary
  atomically, restarts the service and rolls the binary back if health checks
  fail; migrations are compiled into the binary and applied at startup
  (forward-only), with the schema version reported by `rast status`/`doctor`.
- **Packaging and deployment**: POSIX-sh installer usable as
  `curl … | sudo sh` (architecture/OS/systemd detection, SHA-256 verification,
  optional fail-closed minisign/cosign hook, idempotent upgrades preserving
  `/etc/rast`, `/var/lib/rast` and `/srv/rast`, optional Docker worker setup,
  peer-uid restriction on the worker socket) and a safe uninstaller
  (data-preserving by default, typed confirmation for `--purge`); fully
  documented configuration template; nginx, Caddy and Cloudflare Tunnel
  examples; compatibility matrix; security policy; third-party license
  inventory; `rust-toolchain.toml` pinning the build toolchain.
- **CI/CD and testing**: `cargo fmt`, strict `cargo clippy -D warnings` and the
  full test suite (199 unit/integration tests covering safe-path escapes,
  quota races, ACL enforcement, trash restore, worker protocol validation,
  authentication flows and API end-to-end paths), frontend type-check/build
  with Node.js + npm, native x86_64/aarch64 release builds, ShellCheck/YAML and
  installer-asset sync checks, secret scanning, dependency audit reporting, and
  a tag-driven release workflow that publishes `rast-linux-x86_64`,
  `rast-linux-aarch64`, `SHA256SUMS`, `install.sh`, `uninstall.sh` and
  `rast.toml.example` with release notes extracted from this file. A
  clean-environment installer test (`scripts/test-installer-clean.sh`, 64
  checks) installs, upgrades and uninstalls RAST inside a disposable systemd
  container built from the official Ubuntu 24.04 image.

### Security

- Unprivileged HTTP server (loopback bind by default, forwarded headers trusted
  only from configured proxy CIDRs); Docker/root operations delegated to a
  separate worker account over a Unix socket (mode `0660`, group `rast`,
  optional peer-uid allowlist).
- Strict systemd sandboxing for both units: `ProtectSystem=strict` with explicit
  `ReadWritePaths`, `ProtectHome`, `PrivateTmp`, `PrivateDevices`, empty
  capability bounding sets, `NoNewPrivileges`, syscall-group filtering, memory
  limits and `UMask=0027`.
- Per-user filesystem isolation: every path resolved and canonicalised under
  the caller's root, with traversal and symlink-escape rejection before any
  filesystem call; previews of user-supplied active content are served with a
  sandboxing CSP and never execute in the application origin.
- Secrets: master key at `<data_dir>/secret.key` (0600) with derived keys for
  CSRF and AES-256-GCM encryption of application secrets at rest; session
  tokens hashed in the database; release archives verified against
  `SHA256SUMS` by both the installer and `rast update`.
- Installer and uninstaller never modify firewall, DNS, TLS or reverse-proxy
  configuration, and require explicit confirmation before deleting any data.

### Known limitations

- **Release signing is not enabled yet.** Integrity relies on HTTPS plus the
  published `SHA256SUMS`; the installer's fail-closed `RAST_REQUIRE_SIGNATURE`
  (minisign/cosign) path exists for operators who manage their own keys.
- **aarch64 is build-only.** The official `rast-linux-aarch64` binary is built
  on a native arm64 runner, but runtime testing on arm64 hardware is still
  pending; x86_64 is the tested platform. The arm64 build also needs glibc
  >= 2.39 (built on Ubuntu 24.04), while x86_64 needs glibc >= 2.35.
- **glibc + systemd only.** No musl/static build is published, and the
  installer/service units assume systemd. Other init systems are unsupported
  (the binary can run under a custom supervisor, but that is not a supported
  configuration).
- **Docker app path is not exercised against a live daemon in CI.** The worker
  protocol, path/slug/compose validation and Docker-manager error paths are
  unit-tested with a fake worker socket; a live-Docker end-to-end test is not
  part of CI (the clean-environment installer test installs the worker only
  when Docker is present).
- **Proxy request-body limits still apply.** The File Station supports chunked
  resumable uploads for environments with per-request limits (e.g. Cloudflare
  plans cap request bodies), but a proxy's per-request limit is outside RAST's
  control and the chunk size must be configured below it; direct large uploads
  are also bounded by `RAST_MAX_UPLOAD_BYTES`.
- **Not implemented yet:** two-factor authentication, passkey/WebAuthn login,
  remote audit-log forwarding/SIEM integration, and cryptographically chained
  (tamper-evident) audit records. Audit logs are append-only by convention and
  can be altered by an administrator with database access.
- **Known dependency advisory.** `RUSTSEC-2026-0459` (`libsqlite3-sys` 0.37.0,
  CVE-2026-119375) affects the bundled SQLite WAL implementation; the patched
  `>=0.39.0` is blocked by `sqlx 0.9.0`'s dependency constraint and needs an
  upstream update. CI ignores exactly this advisory (any other advisory fails
  the build) and the exposure/limits are documented in
  [SECURITY.md](SECURITY.md#known-dependency-advisory-01).
- Frontend build requires Node.js >= 22 and npm (build-time only); the
  installed server needs neither.

