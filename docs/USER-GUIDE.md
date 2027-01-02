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
- [Web apps with RAST Deploy](#web-apps-with-rast-deploy)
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
  their files, scroll position and typed text. On several devices at once they
  move together: see [Together on one desktop](#together-on-one-desktop).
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
- **Phones** get a layout of their own, one app at a time. Swipe the apps on
  the taskbar to reach the rest; connection status, full screen and the theme
  are in the account menu (your picture, at the end of the taskbar).

### Links

With RAST Browser installed and set up, a link to a website opens there,
whichever app it is in: in a new tab of its window, or in a new window. Without
it, links open in a new tab of the browser you use RAST in. That browser also
gets:

- pages where you sign in or manage an account, such as connecting GitHub,
  Google or Claude to an app: you are signed in there already;
- links you click with Ctrl, ⌘ or Shift held, or with the middle button;
- what needs your RAST sign-in (downloads, previews, web apps at RAST's own
  address) and devices on your own network;
- a page you send there: *More → Open in your own browser* in RAST Browser, for
  websites that turn servers away.

Links to this server's `localhost`, such as the ports in Docker, open in RAST
Browser for administrators.

### Together on one desktop

Sign in on a second device, or let somebody else sign in to the same account
on theirs, and everybody works on the same desktop at the same time.

- **Pointers.** You see where the others point, with their names, at the same
  thing on your screen, also when it has another size. On a phone or tablet a
  dot shows where they touch.
- **Windows** open, move, resize and close for everybody while it happens.
  Whoever grabs a window first moves it. The window you work in stays in front
  of you and keeps your keyboard, whatever the others open; a window somebody
  closed while you used it can be opened again from the message. A phone shows
  one window at a time and chooses its own: new ones wait in its taskbar.
- **What you choose** is the same everywhere: how File Station shows and sorts
  files, folders you open in its tree, what is selected, filters, tabs, folded
  parts, ticked boxes and open dialogs. A menu, a file you are choosing and the
  secret of two-factor sign-in stay on your own screen.
- **Text** appears as it is typed, and several people may type in the same
  field or [Notepad](#notepad) document. A ring shows the field somebody is in.
  [WordCraft and PdfCraft](#wordcraft-and-pdfcraft) documents follow a few
  seconds later: take turns in those.
- **Who is here**: the circles in the taskbar. Click them to see what each one
  works in, to **Follow** somebody (their window and place come along until you
  do something yourself), to say a few words beside your pointer, or to hide the
  pointers.
- **Names**: a phone shows its model, a Mac its chip, a PC its Windows version.
  Click the circles and type another name for the device you are at; it keeps it.

Everybody on a desktop has that account's rights, so share an account only with
people who may do all it can do. Passwords somebody types stay on their own
screen.

## File Station

Your files: **Home** is yours alone; **Shared folders** are the ones an
administrator gave you or your groups.

File Station works like Windows File Explorer, with the best of the Mac's
Finder:

- **Quick access** is where a new window starts: your locations, the folders
  you pinned, and the files you opened last, on any of your devices.
- **Tabs** sit in the title bar: **+** opens one, and so does the middle mouse
  button or **Open in new tab** on a folder. Each tab has its own Back and
  Forward. Drop files on a tab to move them there, or hold them over it to
  open it. The tabs come back with the window.
- **Several windows**: the button beside **+** puts two File Station windows
  side by side, to drag files from one to the other. Drag a tab out of the
  window to make it a window of its own, or onto another window's tabs to put it
  there. **Open in new window** is also in a folder's menu, and **New window** in
  the menu of the taskbar button.
- **Undo** (Ctrl+Z, or the button in the message) takes back renaming, moving,
  copying, deleting and new folders, one after the other. Undo starts over
  after a change in Server folders and after one folder took another one in
  or files were replaced.
- **Quick look**: press Space to see the selected item large, a folder too.
  The arrow keys go on to the next one, Space closes it.
- **Color tags**: right-click items and pick a color. The colors you use are
  listed on the left and show their items from everywhere. Tags are yours
  alone, also in shared folders. They stay with an item when it is renamed or
  moved in RAST, or restored from the recycle bin.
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
  and 2), with picture thumbnails in the icon views. **Columns** (Ctrl+Shift+7)
  shows the folders above to the left and what the selected folder holds to the
  right; Left and Right walk through them. **Gallery** (Ctrl+Shift+8) shows the
  selected item large over a strip of all of them. Click a column heading to
  sort; folders come first.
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

- **Upload** with the button or by dropping files and whole folders on the
  window (or **New** → **Upload folder…**); a few go at the same time, and
  large files upload in parts, so reverse proxies with size limits let them
  through. When a name is taken File Station asks: **Overwrite**, **Keep
  both**, **Rename** or **Skip**, for one file or for all.
- **Open** a file with a double-click or Enter: text files open in
  [Notepad](#notepad), as on Windows, and pictures, PDFs, videos and music in
  the preview, where the left and right arrow keys go to the file before and
  after it. The right-click menu also has **Open in …** for the other apps that
  open the file (such as VS Code).
- **Copy, move and rename** with the toolbar, the right-click menu or
  drag and drop; long copies run as jobs you can follow. When a name is taken
  you choose: **Replace** puts what was there in the recycle bin (two folders
  become one), **Keep both** gives the new one a number. Pasting into the same
  folder makes a copy.
- **Drag files out of RAST** to a folder of your computer, such as the Finder
  or the desktop, in Chrome and Edge. A file goes as it is; a folder or several
  items go as one zip. From Server folders, one file at a time. If the browser
  says **Blocked by your organization**, an extension such as an ad blocker
  stopped it: RAST notices within a few seconds, gets the file ready and tells
  you when to drag it again. After that, select a file, then drag it.
- **Drag files into apps**: Notepad, VS Code, WordCraft and PdfCraft open what
  they know, Terminal types the path, and apps that take files of your computer
  (RAST AI's chat, a mail) take RAST's files too, up to 500 MB at a time. To
  reach a window behind others, hold the files over its button in the taskbar.
- **Download** a file, or select folders or several items and download
  them as one **zip**. **Compress to zip** makes the zip in the folder
  instead. Right-click a `.zip`, `.tar`, `.tar.gz` or `.tar.xz` file and
  choose **Unzip here** to unpack it next to itself; links inside an archive
  are skipped.
- **Share links**: right-click a file or folder and choose **Share link…**
  to get an address anyone can open to download it, without an account.
  Pick how long it works (1 hour to 90 days) and, if you like, a password.
  The same dialog shows the links an item already has, to copy, change or
  stop them, and a small link mark shows on every item you share.
  **Share links…** under **See more** lists all your links and how often each
  was downloaded. A link stops by itself when it expires, when the item is
  moved or deleted, or when your account loses access to it. Server folders
  can't be shared or zipped. An administrator decides who may share, and
  sees everybody's links, in Control Panel → **Share links**.
- **Deleted files** go to the **recycle bin** first, where you restore them
  or empty it.
- **Quota**: File Station shows the space you use and your quota.
- **Server** (administrators, and accounts an administrator allows with
  **Server folders (root)**): the server's own folders, from `/`, read and
  changed as root. Changes here skip the recycle bin, and every one is in
  Activity Logs, marked "as root". RAST's own folders and the top system
  folders stay put; `/proc`, `/sys` and `/dev` are read only.

## Notepad

Notepad opens text files in tabs, as Windows Notepad does: notes, settings
(`/etc`, `.env`, nginx, and files without an extension such as `hosts` or
`Dockerfile`), logs, and quick changes to code. Double-click a text file in
File Station, or open Notepad from Applications. Everyone who may open File
Station may open Notepad; it reads and writes files as you.

- **Tabs**: Alt+N opens a new tab and Alt+W closes one; Ctrl+O opens files,
  and so does dropping them from File Station or your computer. A dot on a
  tab marks unsaved changes.
- **Save** with Ctrl+S, **Save as** with Ctrl+Shift+S and **Save all** with
  Ctrl+Alt+S. A file keeps its own line endings (Windows CRLF or Unix LF) and
  byte-order mark; the status bar shows both, and a click there changes them.
- **Find and replace** with Ctrl+F and Ctrl+H, then Enter, F3 and Shift+F3,
  with Match case, Whole words and Wrap around. **Replace all** is one step
  for Undo (Ctrl+Z).
- **Go to line** with Ctrl+G or a click on Ln/Col; **Time/Date** with F5;
  **Zoom** with Ctrl+Plus, Ctrl+Minus, Ctrl+0 or Ctrl and the mouse wheel;
  **Word wrap** and the **Status bar** in the View menu; the font, the text
  size and spell checking under the gear. With RAST AI installed, the Edit
  menu asks it about the file or the selected lines.
- **Where the file lives** starts the status bar: Home, a shared folder, or
  **Server · root** for a file in Server folders, which Notepad saves as
  root (Activity Logs keeps each change). A click shows the file in File
  Station.
- **Changes made elsewhere** (RAST AI, a program writing a log, another
  page) show at once in a tab without unsaved changes, and a log stays at
  its end. A tab with unsaved changes says so and offers **Show theirs** or
  **Keep mine**, and Save asks before writing over a newer file.
- **Several people in one document**: with others on the same desktop, everybody
  sees the same tabs and types in the same text, new documents included. A save
  is a save for all, and Undo takes back what you typed yourself. What you type
  while your device is offline goes into the document when it is back. When
  somebody discards changes you had too, **Bring them back** is in the message;
  what you are typing in stays.
- **Unsaved text stays in this browser** while you type: after a reload, or
  when Notepad opens again, its tabs come back, as in Windows Notepad, for
  30 days.
- Notepad reads up to 4 MB of a file: a bigger one opens read-only with its
  first 4 MB, and **Download** takes the whole file. For a file of binary
  data it offers File Station and Download. A file your account may only
  read opens read-only, and **Save as** keeps a copy of your own.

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
- **Installed**: everything on this server, with its version and size. What
  the server has from elsewhere (apt, for one) shows as **System**: Python or
  PHP, and the MySQL or MariaDB it runs.
- **Updates**: updates ready to install (**Update all** installs them
  together), and newer releases the catalog has not checked yet.

**MySQL** is there twice on its page. **For the whole server** is the one every
account, website and service uses: an administrator installs it, or updates it
to the newest version, with one click, and RAST saves every database first.
**For each account** is the MySQL app, which gives an account a server of its
own to try things in. See [MySQL and phpMyAdmin](MYSQL.md).

Click a card for its page: pictures of it at work (click one to see it large;
the arrow keys go to the next), **Install**, **Update**, other versions (**Make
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
  with the app's own **Open**, which shows your RAST files. Of two files with
  the same name the second one shows its folder in the app
  (`Report (Drafts).docx`); each is saved as itself.
- **Save** writes back to that file; **Save As** and exports ask for a
  folder in your RAST files.
- **AutoSave**: a document with a file saves itself about 2 seconds after
  you stop typing. Turn it off and on with the **AutoSave** switch — in
  WordCraft it is WordCraft's own switch, at the top left; in PdfCraft it is
  in the window's title bar. The window remembers your choice.
- **Together**: with others on your desktop, the document is saved every few
  seconds and shows on their screens, where each one stays at their own place.
  A frame in somebody's color says that they are writing: take turns, since the
  app knows one writer at a time. When two write at the same moment, both
  versions are kept: the second one goes into a file of its own beside the
  document (`Report (2).docx`), a line above the page says so, and **Show
  Report.docx** goes back to the shared one.
- **A connection that breaks** loses nothing: the window's title keeps its dot
  (•), and the document is saved as soon as the server answers again. Leave
  the page open until then.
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
colours and cursor under the gear. A pasted picture or a file dropped on a
shell, in Terminal and in the terminals of VS Code and RAST Code, is uploaded to
`.cache/rast-paste/` in your home folder and typed as its path (Claude Code
shows it as the picture); files dragged from File Station are typed as their
own paths. A web address in a shell opens with a click, and pointing at it says
where it leads.

- **On several devices** a shell shows everywhere at once, and everybody on the
  desktop may type in it. It has the size of the window somebody typed in last;
  the others show it smaller if they have less room.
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

## Web apps with RAST Deploy

Web Apps is **RAST Deploy** now, an app of RAST Pro: install it in App Center
and open it with a RAST Pro license. RAST itself keeps the engine that builds,
runs and serves web apps, and RAST Deploy drives it. Web apps made with an
earlier RAST keep running at their addresses and domains, with their
databases; RAST Deploy lists them and **Take over** brings each one into its
window, with its settings and variables. The rest of this section describes
that window.

For administrators: put a website or web app online from a folder.

1. **New web app**, then choose the project's folder: in Home, in a shared
   folder, or anywhere on the server (with Server folders). The page says what
   RAST found there and how it will run it.
2. **Deploy**. RAST copies the folder, builds it and, once the app answers,
   serves it at `/app/<name>`.
3. After changing the project, **Deploy again**. The live app goes on until
   the new one works; when a build or a start fails, it simply stays.

Each app has a page with tabs: **Overview**, **Deployments**, **Domains**,
**Variables**, **Database**, **Logs**, **Terminal** and **Settings**. What you save there is
used from the next deployment: the app then shows **Live, changes wait**, and
its button becomes **Deploy changes**.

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
way, put `dockerfile = false` in its `rast.toml`; with **What it is: Pages** the
Dockerfile is not used either.

- **Deployments**: every deploy with its build log. The live one and the one
  before it are kept, and **Roll back** switches in seconds.
- **Variables**: the project's own `.env`, and what RAST keeps besides
  ([below](#variables-and-the-projects-env)).
- **Logs**: what the app prints.
- **Terminal**: a shell in the live deployment, for apps with a server
  ([below](#an-apps-terminal-and-its-migrations)).
- **Data**: files in `$DATA_DIR` (`/data`) stay between deploys; everything
  else in the app's folder is new with each one. **Delete** removes them too.
- **Database** gives the app a MySQL database, on the server's MySQL (the one
  `sudo mysql` opens) or on your own from App Center. Choose a database that
  is there, or let the next deployment make one named after the app
  (`web_<name>`). It gets a user that can use only that one, and the app gets
  `DB_CONNECTION`, `DB_HOST`, `DB_PORT`, `DB_SOCKET`, `DB_DATABASE`,
  `DB_USERNAME`, `DB_PASSWORD` and `DATABASE_URL`; your own Variables with
  these names go first. The app reaches MySQL at the socket
  `/run/mysqld/mysqld.sock` (Laravel reads `DB_SOCKET`; elsewhere use the
  socket, not a host and port), never your home folder or root's password.
  The last command before it goes live can run migrations, and so can the
  app's [terminal](#an-apps-terminal-and-its-migrations). Each deployment keeps
  its database, also when you go back to it. phpMyAdmin shows the database.
  Turning it off, or deleting the app, keeps the database: drop it in
  phpMyAdmin when you no longer need it. More in
  [MySQL and phpMyAdmin](MYSQL.md#web-apps-and-phpmyadmin-on-either-mysql).

### Variables and the project's .env

A project's `.env` goes along with every deployment, so its app reads it as it
does on your computer. **Variables** shows that file:

- **The project's .env**: each variable with its value. Change a value there
  and RAST keeps yours, encrypted, and gives it to the build and the app as an
  environment variable; frameworks let that go before the file. The file
  itself stays as it is, and the arrow brings its value back. **Open the
  file** opens it in a code editor, or in File Station.
- **Only in RAST**: variables the file leaves out, such as a key that does not
  belong in the project.
- **.env.example** and the other `.env` files, folded: RAST says which names
  of the example the app does not have yet, and adds them with one press.
- **Set by RAST**: `PORT`, `HOST`, `DATA_DIR` and the database's. A `PORT` in
  the file is not used.

Passwords, keys and tokens stay hidden until you press the eye. **Paste a
.env** fills in many at once, and **Copy as .env** copies everything on the
page as the text of such a file. A value may use another variable, as in the
file: with `APP_NAME=Shop`, `MAIL_FROM_NAME=${APP_NAME} Mail` gives the app
`Shop Mail`. When the file still has settings for a developer's computer
(`APP_ENV=local`, `APP_DEBUG=true`, `APP_URL=http://localhost`), the page says
what visitors need, and **Fill these in** writes that over them. When the
`.env` changes after a deployment, the page says that the app gets it with the
next one.

Visitors never get a `.env`, also when the app is plain pages. What a build
puts into pages (`VITE_…`, `NEXT_PUBLIC_…`) is for everyone who opens them.
An app from Git shows the files its live deployment got; a repository usually
leaves its `.env` out, so paste yours under **Variables**.

### Apps from a public Git repository

**New web app → A public Git repository** takes the repository's `https://`
address and branch instead of a folder. **Deploy** fetches the branch's
newest commit, and **Deployments** shows which commit each one was made from.
RAST runs Git in a container of the app, never on the server itself.
Passwords and tokens in the address are refused.

Submodules and Git LFS files are not fetched.

An app is deployed when you press **Deploy**, with what its folder or its
branch holds at that moment. RAST Pro, an app package, can also deploy an app
each time its folder changes, or after a push; an administrator lets it in
Control Panel → Hardware → Apps → **Web apps**.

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

**Last command**, such as `php artisan migrate --force` or
`python manage.py migrate`, runs in the new deployment once it answers, with
the app's data. RAST first keeps a copy of `/data` (the newest two copies are
kept, in the app's `snapshots` folder), and a deployment whose command fails
does not go live. Only apps with a server can have one.

### An app's terminal and its migrations

**Terminal** opens a shell in the live deployment, as the app runs there: in
its folder (`/app`), as RAST's service account (not root), with its variables
and its database, and on its network alone. Run what a deployment does not do
by itself there, such as `php artisan migrate --force`, `php artisan tinker` or
`python manage.py createsuperuser`. What you change in the folder lasts until
the next deployment; `/data` stays.

The session stays while you look at another tab of the app, and ends when you
leave the app's page. When a newer deployment goes live, the tab offers a
session in it. For Laravel, Laravel for Rust, Django and Rails the tab shows
the migration command: **Type it in** puts it at the prompt (Enter runs it),
and **Run it each time** makes it the **Last command**, which runs in each new
deployment once RAST has kept a copy of `/data`. Each session opened is
audited (`webapp.terminal`), never the commands typed.

The database's user and password are RAST's: it makes them with the database
and gives them to the app (**Database** above; **Variables**, under **Set by
RAST**). The terminal has them too, so the framework's own commands reach the
database without a password to type.

**It goes live**: **By itself** makes a deployment live once it passes the
checks. **When I press Promote** keeps it waiting at an address of its own
while the live one goes on: open it with **Look at it**, at the top of the
app's page or under **Deployments**, then **Promote**. The last command runs
at Promote, and the new server is watched for its first minutes as with any
deploy. A newer deployment that passes the checks takes the waiting one's
place.

### Data kept between deploys

Each deployment is a fresh copy of the project, so files the app writes there
(uploads, a SQLite database, logs) are gone after the next deploy. Paths in
**Settings → Files that stay between deployments**, one per line, live in the
app's `/data` folder instead, and the deployment gets a link to them. The
first deploy moves what the project has there into `/data`; later deploys keep
what the app wrote and drop their own copy. A path the project does not have
yet becomes an empty folder; one with an extension, such as `app.db`, is a
file the app makes itself.

When the field is empty, RAST keeps what it knows each framework needs:
Laravel's `storage` and `database/database.sqlite` (Laravel for Rust too),
and Django's `db.sqlite3`. Paths are inside the project, such as `storage` or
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
root = "apps/web"            # the folder of the project the app is in
image = "perl:5.42"          # for a language RAST has no plan for
background = true            # a bot or a worker: it has no pages

[pages]                      # pages of another folder, before the server
root = "client"
build = "npm run build"      # without these two: as RAST finds them
dir = "dist"
paths = ["/api", "/ws"]      # what the server answers

[programs]                   # what runs all the time beside the server
queue = "php artisan queue:work"

[schedules.clean-up]         # a command at set times
command = "php artisan app:clean-up"
at = "0 3 * * *"             # minute, hour, day, month, weekday
zone = "Asia/Jakarta"        # without it: the server's time
```

Every field is optional. What **Settings** says comes first, then
`rast.toml`, then what RAST finds by itself. A `rast.toml` with a field RAST
does not know, or a value it cannot use, stops the deploy and says why.

**Pages and a server in one project** become one app at one address: visitors
open the pages, and the server answers what they ask of it. A request goes to
the server when it is under one of `paths`, sends something (`POST`) or opens
a WebSocket, and when the pages have no such file. Write `"/api -> /"` for a
server that knows `/users` where the pages ask for `/api/users`, as many a
development server's proxy has it. `pages = false` leaves the pages out.

**Programs** start with each deployment, in the place of the ones before, and
go back with it. They have the app's files, variables and database. One that
ends is started again; one that ends right away keeps its deployment from
going live. **Commands at set times** run in the live deployment, one run of
each at a time; **Overview** has their last runs and what they printed, and
**Run it now**. Neither runs for the preview of a pull request.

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

Write the domain and press **Connect**; with `example.com`, RAST offers
`www.example.com` too. RAST then looks at the domain and shows its way to the
app, with the step it is at and what to do there:

| Step | What RAST looks at |
| --- | --- |
| **DNS at Cloudflare** | With a Cloudflare Tunnel, the domain's DNS has to be at Cloudflare, in the tunnel's account. The domain stays registered where you bought it; only its nameservers change |
| **DNS record** | A record that leads to this server. RAST shows the one to add, to copy, or adds it for you |
| **Tunnel to RAST** | Whether the tunnel, or the web server in front of RAST, hands the name to RAST, and which rule sends it elsewhere |
| **HTTPS** | The certificate. Cloudflare's free one covers `example.com` and `shop.example.com`, not `a.shop.example.com` |

RAST keeps checking, and **Check now** looks at once. **Live, with HTTPS**
means that the domain opens this app; visitors who come over HTTP are sent on
to HTTPS.

**For every app** has what holds for the whole server:

- **How visitors reach this server**. RAST finds a Cloudflare Tunnel that runs
  here by itself, with its ID, whether it is connected, and whether it hands
  names to RAST. **Use another way** is for a public IP address with Caddy or
  nginx, a host name that leads here, or a tunnel on another machine. The
  tunnel or web server hands every name it has no rule for to RAST's address
  for apps, `http://127.0.0.1:8722`, once
  ([how](INSTALL.md#domains-for-web-apps)).
- **A name for every app** gives every app an address without connecting
  domains one by one: with `example.com` the app `shop` answers at
  `shop.example.com`, and a deployment that waits for Promote at
  `shop--staging.example.com`. It needs one DNS record, `*.example.com`. Names
  that have a record of their own stay as they are.
- **Records at Cloudflare**: with an API token RAST adds the DNS records
  itself when you connect a domain. **Add a token** opens Cloudflare's page
  with the permissions filled in (Zone → Read and DNS → Edit). RAST keeps the
  token encrypted and never shows it again, and only adds records: one that
  leads elsewhere stays, and RAST tells you.

A domain opens the app for everyone, so it answers while **Who can open it**
is **Everyone with the address**. Choose a domain unrelated to
RAST's own for an app you trust less.

## Control Panel

The Control Panel opens on **All settings**: what **needs attention** (an
alert that is on, a disk or an account almost full, a certificate about to
expire, a new version), when there is something, and every page you may open,
as a tile with one line on what it holds, by group. The sidebar has a search box
that also finds the tabs inside pages ("iptables", "2fa", "dns") and the
settings themselves: "idle" or "site name" opens the page and lights up the
row. The start menu's search does the same. The title says where you are, such
as **Security › Sign-in & Blocking › Auto Block**; its first part leads back.
The sidebar also has your account card at the top (it opens **Profile**), **All
settings**, and the pages under these groups:

| Group | Pages |
| --- | --- |
| **Personal** | **Profile** (name, password, 2-factor sign-in, your browsers and apps that open windows as you) · **Appearance** |
| **Users & Files** | **Users & Groups** (for others: **My Groups**) · **Shared folders** · **Share links** · **Storage** |
| **Network & Security** | **Network** (read only) · **Security** |
| **Services** | **Mail** |
| **System** | **Components** · **Hardware** · **Alerts** · **Overload protection** · **Update** · **Settings** |

Accounts that are not administrators see only the pages they may open;
Share links, Network & Security, Hardware, Alerts, Overload protection, Update
and Settings are for administrators. In a narrow window the sidebar becomes a row of icons.

**Share links** (administrators) lists every link people made in File Station
to share a file or folder without an account: whose it is, how long it works,
how often it was downloaded and whether it works right now. Copy or stop any of
them. **Rules** decide who may share (everyone who has File Station,
administrators only, or nobody), whether files in a shared folder may only be
shared by people who can change them, whether new links need a password, and
how long a link may last. A link whose owner may no longer share **pauses**,
and works again when they may.

**Security** (administrators) has five tabs:

- **Overview** checks the server and says what to fix first: administrators
  without 2-factor sign-in, the firewall, ports open to everyone, SSH,
  certificates, updates and backups. Every finding has a button to the page,
  or the install, that deals with it.
- **Ports & Firewall** lists every port in use with the program or container
  behind it and who can reach it: only this server, your network, Tailscale or
  everyone. **Open a port** starts from a service ("Minecraft"); **Change** and
  **Close** are on every row, and **Show the commands** tells what RAST runs.
  Docker opens its ports past the firewall (ufw); RAST shows that and can close
  them too. The **Firewall** part turns ufw on and off, lists every rule and
  shows what was turned away.
- **Domains** gives a program or container of this server a name of its own,
  such as `notes.example.com`. **Add domain**, choose what it opens and who may
  open it: people with a RAST account (they sign in to RAST first), your
  network and Tailscale, or everyone. RAST follows the name the way visitors do
  and shows the step where it stops: DNS, the tunnel, HTTPS or the program. With
  a Cloudflare Tunnel on the server no port has to be open. Give RAST a
  Cloudflare token and it adds the DNS record as well; it never changes a record
  that is there. **Certificates**, beside it, watches when certificates expire.
- **Sign-in & Blocking** holds session, 2-factor and lockout rules, **Auto
  Block** of addresses that keep guessing, and fail2ban for SSH.
- **Advanced** shows iptables and the CPU's protections.

**A firewall change asks "Still connected?"** Press **Keep** and it stays.
Without an answer within a minute the old rules return by themselves, also when
your browser, or RAST itself, no longer answers. So a mistake never locks you
out for longer than a minute. Opening a port reaches your own network and
Tailscale; visitors from the internet stop at your router, so for them use a
domain (a tunnel needs no open port) or let the router pass the port on.

The firewall, fail2ban, automatic security updates and CPU microcode install
with one click.

**Alerts** (administrators) tells you when the server needs attention: a
disk filling up, CPU or memory staying high, or a Docker container that was
running and has stopped, keeps restarting or reports itself unhealthy. Every
administrator gets a notification; alerts can also go by email (through
RAST's Mail, so Mail needs a domain and, for outside addresses, sending set
up). With RAST Pro, the **Channels** tab sends them on to Discord, Telegram,
WhatsApp, Slack, Teams, Google Chat and any webhook.
Set the thresholds, how long a problem must last, containers to ignore and a
cooldown on the page, and use **Send a test alert** to check that messages
arrive. Each problem sends one message when it starts and, if you like, one
when it is over. Alerts are on from the start (notifications only), and they
carry on across restarts: a container that was running before a reboot and
did not come back is reported too.

**Overload protection** (administrators) keeps one program from taking the
whole server down. RAST watches memory, disk, processor and the number of
processes, and when one program takes so much that others would stop, it limits
that program alone:

- **Memory:** it gets no more. If it goes on, RAST pauses it where it stands,
  so a test that leaks in Terminal leaves the terminal, and everything else,
  as fast as before.
- **Disk:** a copy that others wait for runs slower, and gets faster again as
  soon as they are fine.
- **Processor:** the others go first.
- **Processes:** a program that starts itself again and again can start no
  more.

You get a notification (and an email, if **Alerts** sends them), and the page
shows what is limited now. The person whose program it is hears about it too. A
paused program goes on by itself once there is enough memory again, or:

- **End** the program, or **Restart** the service.
- **Let it go on** for an hour. RAST steps in again only when nothing is left.
- **Never limit** a service that may take everything, such as a big
  calculation. **Add a program** does the same before anything happens.

Databases may take nearly all the memory, and RAST never pauses or ends them.
**Lately** shows what happened, also before a restart of the server. Protection
is on from the start; it needs the root helper (`sudo rast terminal enable`).

**Update** (administrators) checks for new RAST releases every 6 hours and
updates with **Update now**; RAST restarts by itself and the desktop offers
**Reload**.

**Users & Groups** decides who may open which app and folder. Open a group, or
an account, and its tabs hold the rules: one row for every shared folder and
every app, the ones from App Center included. **Inherit** leaves things as they
are, **Allow** opens, and **No Access** always wins. **Effective access**
explains, for one account, why it may or may not open something.
