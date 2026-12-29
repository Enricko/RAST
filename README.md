<div align="center">

# RAST

### Resource Administration & Storage Toolkit

**Turn any Linux server into a fast, self-hosted web desktop — shipped as a single Rust binary.**

Files, mail, live metrics, Docker Compose stacks, browser terminals, NAS-style permissions, an AI assistant that works inside your apps, and an App Center for runtimes and apps — all in one lightweight web desktop, with no Node.js or external database on the server.

[![CI](https://github.com/Enricko/RAST/actions/workflows/ci.yml/badge.svg)](https://github.com/Enricko/RAST/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/Enricko/RAST?filter=v%2A&style=flat)](https://github.com/Enricko/RAST/releases/latest)
[![Platforms](https://img.shields.io/badge/platforms-linux%20x86__64%20%7C%20aarch64-informational?style=flat)](docs/COMPATIBILITY.md)
[![License: AGPL-3.0](https://img.shields.io/badge/license-AGPL--3.0-blue.svg?style=flat)](LICENSE)
[![Last commit](https://img.shields.io/github/last-commit/Enricko/RAST?style=flat&color=10b981)](https://github.com/Enricko/RAST/commits/main)

[![Stars](https://img.shields.io/github/stars/Enricko/RAST?style=flat&color=eab308)](https://github.com/Enricko/RAST/stargazers)
[![Forks](https://img.shields.io/github/forks/Enricko/RAST?style=flat&color=3b82f6)](https://github.com/Enricko/RAST/network/members)
[![Watchers](https://img.shields.io/github/watchers/Enricko/RAST?style=flat&color=6366f1)](https://github.com/Enricko/RAST/watchers)
[![Contributors](https://img.shields.io/github/contributors/Enricko/RAST?style=flat&color=0ea5e9)](https://github.com/Enricko/RAST/graphs/contributors)
[![Downloads (all time)](https://img.shields.io/github/downloads/Enricko/RAST/total?style=flat&color=1b6d43)](https://github.com/Enricko/RAST/releases)
[![Clones in the last 14 days](https://raw.githubusercontent.com/Enricko/RAST/repo-stats/clones.svg)](#project-activity)
[![Repository views in the last 14 days](https://raw.githubusercontent.com/Enricko/RAST/repo-stats/views.svg)](#project-activity)

[Website](https://runrast.com) · [Live demo](https://runrast.com/demo/) · [Quick Start](#quick-start) · [Features](#what-you-get) · [Documentation](#documentation) · [Changelog](CHANGELOG.md) · [Support](#support) · [Report an Issue](https://github.com/Enricko/RAST/issues/new/choose)

</div>

<br />

![RAST Desktop](docs/screenshots/desktop.jpg)

> **Status:** pre-1.0, released often (latest release linked above). APIs and data formats may still change before 1.0 — read the [Changelog](CHANGELOG.md) and [Operations](docs/OPERATIONS.md) before you upgrade a production server.

---

## Why RAST?

- **One binary, small footprint** — Rust + Axum with the frontend embedded and SQLite inside: the web server and the Docker worker are two small native processes.
- **A real desktop in the browser** — windows, taskbar, pinned apps, a phone layout, light and dark themes, wallpapers, and every window kept in sync live across tabs and devices.
- **NAS-grade access control** — groups, shared-folder and app rules, per-user overrides with an **Effective Access** inspector, live revocation and a full activity log.
- **An AI assistant that works in your apps** — **RAST AI** chats with the models you connect, uses your files, a browser and the server's tools, and writes in your own WordCraft window while you watch and edit.
- **Stays up when a program runs wild** — one program that takes all memory, disk or processor is limited by itself, and everything else goes on as fast as before. You are told, and decide what happens to it.
- **Extensible with App Center** — verified language runtimes (Python, Go, Node.js, Rust, Java, .NET, Bun, Zig and more), **RAST AI**, **RAST Browser**, **RAST DB Studio**, and web apps such as **WordCraft** and **PdfCraft**, which open and save your RAST files.
- **Security-first defaults** — no default password, Argon2id, 2-factor sign-in, an isolated Docker worker, firewall and fail2ban tools in Control Panel, and signed build provenance on every release.

---

## How RAST compares

RAST is a self-hosted web desktop for one Linux server and the people who use it. Other tools are better at other jobs:

| You want | Take |
| --- | --- |
| A desktop in the browser for a server that several people use | **RAST** |
| One-click Docker apps at home | [CasaOS](https://runrast.com/compare/casaos/) |
| To administer disks, services and virtual machines | [Cockpit](https://runrast.com/compare/cockpit/) |
| Forms for BIND, Apache, Samba and other services | [Webmin](https://runrast.com/compare/webmin/) |
| Containers on many hosts, or Kubernetes | [Portainer](https://runrast.com/compare/portainer/) |
| One NAS device with disks and system from one maker | [Synology DSM](https://runrast.com/compare/synology-dsm/) |

Each link leads to RAST and that tool side by side, with when to choose which. The name is short for Resource Administration & Storage Toolkit: it has nothing to do with the RAST allergy test or the RAST genome annotation service.

---

## What you get

Work together: open your desktop on several devices and everybody on it sees the
others' pointers, windows that move while they are dragged and text as it is
typed, as in Figma. See [Together on one desktop](docs/USER-GUIDE.md#together-on-one-desktop).

### Built-in apps

| App | What it does |
| --- | --- |
| **File Station** | Browse, upload (whole folders and very large files), download (folders as a zip), zip and unzip, share with expiring links, rename, copy, move, preview (videos and music too) and restore files in your home and shared folders, with quotas and **Open with**. Administrators (and accounts they allow) also open the **Server** location: the server's own folders, as root, with every change in Activity Logs. |
| **Notepad** | Plain text in tabs, like Windows Notepad: notes, settings (`/etc`, `.env`, nginx, files without an extension), logs up to 4 MB and quick code changes, with find and replace, go to line, zoom, and the file's own line endings. A double-click in File Station opens text here; it follows changes made elsewhere and keeps unsaved text in the browser. See [Notepad](docs/USER-GUIDE.md#notepad). |
| **Mail** | Email on your own domain in a Gmail-like window: an address per account, shared addresses for teams, Cloudflare, SMTP, IMAP, webhooks or RAST's own mail server on port 25. See [Mail](docs/MAIL.md). |
| **Applications** | One launcher for every app an account may open; pin apps to the desktop or the taskbar. |
| **App Center** | Install, update, switch and roll back runtimes and apps from a signed catalog, server components (such as LibreOffice), and packages from GitHub Releases. |
| **Terminal** | Tabbed browser shells that survive reloads: root shells for administrators (after `sudo rast terminal enable`) and sandboxed shells for accounts they allow. See [Terminal](docs/TERMINAL.md). |
| **VS Code** *(App Center)* | Visual Studio Code (code-server) in a window, per person in a sandbox with their home folder; new code-server releases arrive as App Center updates. See [VS Code](docs/VSCODE.md). |
| **MySQL and phpMyAdmin** *(App Center)* | Each account's own MySQL server, in a sandbox with its databases in the home folder, and phpMyAdmin for it, signed in. See [MySQL and phpMyAdmin](docs/MYSQL.md). |
| **Resource Monitor** | Live and 30-day CPU, memory, swap, disk, network, process and container metrics, per core, per disk and per interface. |
| **Docker** *(optional)* | Deploy and manage Docker Compose stacks through an isolated worker. |
| **Backup Center** *(optional)* | Database and configuration backups, optional full-server rollback snapshots, schedules, retention and restore. |
| **Web apps** | With RAST Deploy, an app of RAST Pro: deploy websites and web apps from a folder or a Git repository. RAST's engine builds them, runs each in a container of its own at `/app/<name>`, rolls back to the deployment before, and keeps them online while RAST itself restarts. |
| **Activity Logs** | Who did what, when, and with what result — for every action. |
| **Control Panel** | Profile and 2-factor sign-in, appearance, users and groups, shared folders, storage, mail, **Network**, **Security** (sign-in policy, firewall, iptables, fail2ban, Auto Block, certificates, CPU mitigations), components, **Overload protection**, **Update** and settings. |

### From App Center

| App | What it does |
| --- | --- |
| **RAST AI** | An AI assistant for every account: 26 model providers (API keys or plan sign-ins, several accounts each with round robin), agents and skills, memory between chats, files and artifacts, a sandboxed web browser, GitHub, usage limits per account, and group spaces. It works inside apps: in **WordCraft** it writes in your own window while you watch and edit, and its work goes on when your browser closes. |
| **RAST Browser** | A web browser in a RAST window: tabs, search, favorites, files to save, full screen, and video with sound. The browser you are in draws the pages, and the server passes their connections on. Links in RAST's apps open in it, and administrators also reach the programs on this server's `localhost`, wherever they are. Needs RAST 0.15.2 and two web addresses, which an administrator chooses the first time it opens. |
| **RAST DB Studio** | PostgreSQL, MySQL, MariaDB and SQLite in one window: each account's own databases and, for administrators, this server's and other servers'. SQL editors with completion and query plans, a query builder, rows to edit, ER diagrams, a comparison of two databases that writes the migration, CSV, JSON and SQL import, and backups and restores. |
| **WordCraft** · **PdfCraft** | Word-style documents and PDFs in a desktop window. They open and save your RAST files, save by themselves (**AutoSave**), and WordCraft gets Word's and Google Docs' fonts. |
| **Runtimes** | Python, PHP, Go, Node.js, Rust, Java (Temurin), Kotlin, C/C++, Zig, .NET, Bun, Deno, Flutter/Dart, Composer, CMake, Gradle and Maven, each in several versions, on every account's `PATH`, and PostgreSQL. |

Everything updates live: one authenticated event stream per tab keeps files, apps, containers, backups, logs and settings current, including changes made outside RAST.

---

## Screenshots

| | |
| :---: | :---: |
| **Sign in** | **File Station** |
| ![Sign in](docs/screenshots/login.jpg) | ![File Station](docs/screenshots/file-station.jpg) |
| **Dark theme** | **App Center** |
| ![Dark theme](docs/screenshots/dark-theme.jpg) | ![App Center](docs/screenshots/package-center-all.jpg) |
| **Personalize** | **Wallpaper crop** |
| ![Personalize](docs/screenshots/personalize.jpg) | ![Wallpaper crop](docs/screenshots/wallpaper-crop.jpg) |
| **Appearance** | **Resource Monitor** |
| ![Appearance](docs/screenshots/control-panel-appearance.jpg) | ![Resource Monitor](docs/screenshots/resource-monitor.jpg) |
| **Users & Groups** | **Effective Access** |
| ![Users & Groups](docs/screenshots/user-groups-groups.jpg) | ![Effective Access](docs/screenshots/user-groups-effective-access.jpg) |

<p align="center">
  <strong>Phone layout</strong><br />
  <img src="docs/screenshots/mobile.jpg" alt="RAST on a phone" width="320" />
</p>

---

## Quick Start

**Requirements:** Linux (`x86_64` or `aarch64`) with `systemd`. See [Compatibility](docs/COMPATIBILITY.md) for glibc versions. Docker is optional.

```bash
# 1. Install the latest release (checksum-verified)
curl -fsSL https://runrast.com/install.sh | sudo sh

# 2. Create the first administrator (on the command line: RAST has no default password)
sudo -u rast rast user create-admin admin --password-stdin

# 3. Put 127.0.0.1:8720 behind your HTTPS reverse proxy (or Cloudflare Tunnel) and sign in
```

<details>
<summary>Inspect first, dry-run, pin a version, or verify build provenance</summary>

```bash
# Download and read the installer before running it
curl -fsSLO https://github.com/Enricko/RAST/releases/latest/download/install.sh
less install.sh
sudo sh install.sh

# See what the installer would do, changing nothing
curl -fsSL https://github.com/Enricko/RAST/releases/latest/download/install.sh | sh -s -- --dry-run

# Install one exact release
curl -fsSL https://github.com/Enricko/RAST/releases/latest/download/install.sh | sudo sh -s -- --version 0.12.0

# Require Sigstore build-provenance verification (gh CLI 2.49+)
curl -fsSL https://github.com/Enricko/RAST/releases/latest/download/install.sh \
  | sudo sh -s -- --verify-attestation
```

</details>

The installer creates the `rast` service account, `/etc/rast/`, `/var/lib/rast/` and `/srv/rast/`, installs `rast.service`, and listens on `127.0.0.1:8720`. The [install guide on runrast.com](https://runrast.com/install/) shows every step up to HTTPS; [Installation](docs/INSTALL.md) covers reverse proxies, flags and pinning; [Getting started](docs/USER-GUIDE.md#getting-started) covers your first sign-in.

**Updating:** Control Panel → **Update** (administrators get a notification when a release is out), or `sudo rast update`. Back up first — see [Operations](docs/OPERATIONS.md#updates).

---

## Security

- **Sign-in** — Argon2id passwords, 2-factor authentication (required for administrators or everyone, if you choose), sign-in rate limits, lockout per name and address, Auto Block for addresses that keep guessing, and no public registration.
- **Sessions** — server-side sessions stored as SHA-256 hashes; `HttpOnly`, `Secure`, `SameSite=Lax` cookies; a CSRF token on every change; idle sign-out; and a session list where you sign other browsers out.
- **Files** — homes isolated per account, with path-traversal and symlink-escape checks on every route; root access to the server's folders only for administrators and the accounts they allow.
- **Separation** — Docker runs through its own worker (`rast-worker.service`); root shells and root file access go through a separate root helper; apps from App Center run in a sandbox and open windows as you only with your consent.
- **The server itself** — firewall (ufw), iptables, fail2ban, certificate expiry and CPU mitigations in Control Panel → Security, with notifications when something stops or expires.
- **Releases** — every release publishes `SHA256SUMS` and keyless Sigstore build-provenance attestations.

RAST's first security audit is fixed in full in 0.12.0 ([remediation record](security-audit-remediation.md)). To report a vulnerability, see [SECURITY.md](SECURITY.md).

---

## Documentation

Start at the **[documentation index](docs/README.md)**.

| For | Guides |
| --- | --- |
| **Everyone** | [User guide](docs/USER-GUIDE.md) — the desktop, File Station, Notepad, Mail, RAST AI, WordCraft and PdfCraft, Terminal, Control Panel |
| **Server owners** | [Installation](docs/INSTALL.md) · [Compatibility](docs/COMPATIBILITY.md) · [Configuration](docs/CONFIGURATION.md) · [Operations: backup, update, rollback](docs/OPERATIONS.md) · [Mail setup](docs/MAIL.md) · [Terminal](docs/TERMINAL.md) |
| **App developers** | [App packages](docs/APP-PACKAGES.md) · [HTTP API](docs/API.md) · [Realtime events](docs/REALTIME.md) · [Package icons](docs/PACKAGE-ICONS.md) · [Package catalog](https://github.com/Enricko/rast-packages) |
| **Contributors** | [Architecture](docs/ARCHITECTURE.md) · [Access policy](docs/GROUPS.md) · [Changelog](CHANGELOG.md) · [Security policy](SECURITY.md) |

---

## Configuration & building from source

Settings live in `/etc/rast/rast.toml` or `RAST_*` environment variables — see [Configuration](docs/CONFIGURATION.md) and `.env.example`.

| Item | Default |
| --- | --- |
| Configuration | `/etc/rast/rast.toml` |
| Database, backups, app data, fonts | `/var/lib/rast/` |
| User files and shared folders | `/srv/rast/` |
| Binary | `/usr/local/bin/rast` |
| Services | `rast.service`, `rast-worker.service`, `rast-terminal.service` (root helper, optional) |

<details>
<summary>Build from source (Rust + Node.js 22+)</summary>

Node.js and npm are needed **only to build the frontend** — an installed server never runs Node.js.

```bash
git clone https://github.com/Enricko/RAST.git
cd RAST
npm --prefix frontend ci
npm --prefix frontend run build
cargo build --release --locked --bin rast
./target/release/rast version
```

</details>

---

## Project activity

The badges at the top combine live GitHub stats with daily GitHub Traffic snapshots — **no third-party analytics or tracking pixels**:

- **Stars, Forks, Watchers, Contributors, Last commit, Downloads:** live Shields.io badges from GitHub's public API. **Downloads** counts release asset downloads across all releases.
- **Clones (14 days)** and **Repository views (14 days):** GitHub Traffic's rolling counts (not telemetry from RAST servers), saved daily by GitHub Actions to the `repo-stats` branch.

See [Repository stats](docs/REPO-STATS.md) for setup and exact definitions.

---

## Contributors

Thank you to the people who make RAST better:

| Who | Contribution |
| --- | --- |
| **Ugur Celik** ([@ucsurf](https://github.com/ucsurf)) | Security: found and privately reported a gap in the access rules for share links, with a suggested fix |

Found a security issue? [Report it privately](SECURITY.md#reporting-a-vulnerability). Reports that lead to a fix are credited here, in the security policy and in the release notes, unless you prefer to stay anonymous. To send code, start with [CONTRIBUTING.md](CONTRIBUTING.md).

---

## Support

RAST is free and open source (AGPL-3.0). If it saves you time on your server or homelab, you can support its development:

[![Saweria](https://img.shields.io/badge/Saweria-Lufria-faae2b?style=for-the-badge)](https://saweria.co/Lufria)
[![Buy Me a Coffee](https://img.shields.io/badge/Buy%20Me%20a%20Coffee-enrickoputw-FFDD00?style=for-the-badge&logo=buy-me-a-coffee&logoColor=000000)](https://buymeacoffee.com/enrickoputw)

- **Indonesia (QRIS / GoPay / OVO / DANA / LinkAja):** [saweria.co/Lufria](https://saweria.co/Lufria)
- **International:** [buymeacoffee.com/enrickoputw](https://buymeacoffee.com/enrickoputw)

---

## License

**AGPL-3.0-only** — the GNU Affero General Public License v3.0. The full text is in [LICENSE](LICENSE).

In plain language:

- **Self-host freely.** Run RAST on your own servers, at home or at work, for any number of users. Using RAST as-is places no source-sharing obligation on you.
- **Fork freely.** Modify it, learn from it, build on it — the code is open source.
- **Share your changes when you ship them.** If you distribute a modified version, or run a modified version as a network service that others use, you must make the source of your modifications available to those users under the AGPL-3.0. That is what keeps RAST and its derivatives open.
- **The name and logo are separate.** "RAST" and its logo are not covered by the code license — forks must use a different name and logo. See [TRADEMARK.md](TRADEMARK.md).
- **Need non-AGPL terms?** A commercial license is available if the AGPL does not fit your product or business — contact the maintainer via the contact options on [GitHub](https://github.com/Enricko). Contributing requires signing the [CLA](CLA.md).
- **Older releases stay MIT.** Releases up to and including `v0.12.0` were published under the MIT license and remain MIT for everyone who obtained them — see [Legacy MIT license](docs/LEGACY-MIT-LICENSE.md).

Dependency licenses are listed in [Third-party licenses](docs/THIRD-PARTY-LICENSES.md).
