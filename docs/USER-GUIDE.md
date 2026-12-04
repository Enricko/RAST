# User guide

How to use RAST once it is installed: the desktop, each app, and the
settings that are yours. Server owners set RAST up with
[Installation](INSTALL.md) and keep it running with
[Operations](OPERATIONS.md).

- [Getting started](#getting-started)
- [The desktop](#the-desktop)
- [File Station](#file-station)
- [Mail](#mail)
- [Browser](#browser)
- [App Center](#app-center)
- [RAST AI](#rast-ai)
- [WordCraft and PdfCraft](#wordcraft-and-pdfcraft)
- [Terminal](#terminal)
- [Resource Monitor, Docker, Backup Center and Activity Logs](#resource-monitor-docker-backup-center-and-activity-logs)
- [Sandbox Studio](#sandbox-studio)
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
- **Applications** (the start button) lists every app your account may
  open. Drag an app to the desktop or the taskbar to pin it.
- **Notifications** (the bell in the taskbar) collects what RAST and your
  apps tell you: updates, finished jobs, expiring certificates and more.
- **Personalize** (right-click the desktop) sets the wallpaper (also your own
  picture, cropped per screen), light or dark mode, the accent colour,
  widgets and each screen's scale.
- **Phones** get a layout of their own, one app at a time.

## File Station

Your files: **Home** is yours alone; **Shared folders** are the ones an
administrator gave you or your groups.

- **Upload** with the button or by dropping files on the window; large
  files upload in parts, so reverse proxies with size limits let them
  through.
- **Open** a file in its app (double-click) or choose one with **Open
  with**. Pictures, PDFs and text files preview in place.
- **Copy, move and rename** with the toolbar, the right-click menu or
  drag and drop; long copies run as jobs you can follow.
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

## Browser

Google Chrome running on your RAST server, in a window of your desktop.
Pages open on the server and you see them live, with your mouse and
keyboard; you can close your computer's browser and your tabs stay open on
the server.

- **Your own browser**: your tabs, sign-ins, cookies and history are yours
  alone, kept on the server between visits. Closing the window leaves the
  browser running for 30 minutes; when it has closed, your tabs open again
  the next time.
- **Address bar**: type a web address, or words to search (**⋯ → Search
  with** picks Google, DuckDuckGo, Bing or Brave Search).
- **Tabs**: up to 10. Links that open a new window open as a tab.
- **Private window** (**⋯ → New private window**): a separate browser that
  keeps no history, cookies or sign-ins; everything goes when it closes.
- **Downloads** go to **Downloads** in your Home folder (they count towards
  your quota); the download button lists the recent ones.
- **Uploads**: when a page asks for a file, File Station's picker opens and
  you choose from your RAST files.
- **Copy and paste** work with your computer's clipboard (text).
- **Clear browsing data** (**⋯**) signs you out of every site and removes
  your history, cookies and cache.
- **Close the browser** (**⋯**) stops Chrome on the server now.

Pages reach the public internet only: addresses on the server itself or on
your private network (your router, other computers at home) stay out of
reach, so a web page can never get into your network. Sound, extensions
and saved passwords are left out of this first version.

Administrators always have the Browser; other accounts get it when an
administrator allows it in Control Panel → **Users & Groups**. The server
runs 4 browsers at a time. [Operations](OPERATIONS.md#browser) has the
details for server owners.

## App Center

App Center installs and updates what RAST can run:

- **Apps** such as **RAST AI**, **WordCraft** and **PdfCraft**.
- **Runtimes**: Python, PHP, Go, Node.js, Rust, Java, Kotlin, C/C++, Zig,
  .NET, Bun, Deno, Flutter/Dart and build tools, each in several versions,
  ready in Terminal shells.
- **Server components** such as LibreOffice.

Click a tile for its page: **Install**, **Update**, other versions (**Make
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

Shells in the browser, in tabs that survive a reload.

- **Administrators** get root shells once the root helper is on
  (`sudo rast terminal enable` on the server).
- **Other accounts** an administrator allows get a sandboxed shell of their
  own, without network access.

See [Terminal](TERMINAL.md) for the details.

## Resource Monitor, Docker, Backup Center and Activity Logs

- **Resource Monitor**: live CPU, memory, swap, disks, network and
  containers.
- **Docker**: run Docker Compose stacks; start and stop them and read
  their logs. Docker work goes through RAST's own worker, separate from the web
  server.
- **Backup Center**: back up RAST's database and configuration, and
  optionally the server itself for a full rollback; schedules and how long
  backups stay. See [Operations](OPERATIONS.md#backup).
- **Activity Logs**: every action — who, what, when and the result —
  searchable.

Docker and Backup Center are optional; App Center installs and removes
them.

## Sandbox Studio

For administrators: start a web project, run it, preview it as desktop,
tablet or phone, publish it at `/app/<name>`, and package it as an app for
App Center.

## Control Panel

Pages in four groups, with a search box that also finds the tabs inside
them:

| Group | Pages |
| --- | --- |
| **Personal** | **Profile** (name, password, 2-factor sign-in, your browsers and apps that open windows as you) · **Appearance** |
| **File Sharing** | **Shared folders** · **Users & Groups** (for others: **My Groups**) |
| **Connectivity** | **Network** (read only) · **Security** · **Mail** |
| **System** | **Storage** · **Components** · **Update** · **Settings** |

**Security** (administrators) has tabs for sign-in and session policy,
2-factor and lockout rules, the firewall (ufw), iptables, fail2ban, **Auto
Block** of addresses that keep guessing, SSL certificates and their expiry,
and CPU mitigations. fail2ban, ufw and CPU microcode install with one click.

**Update** (administrators) checks for new RAST releases every 6 hours and
updates with **Update now**; RAST restarts by itself and the desktop offers
**Reload**.

**Users & Groups** decides who may open which app and folder.
**Effective Access** explains, for one account, why it may or may not open
something.
