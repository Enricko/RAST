# RAST documentation

Everything about RAST, by what you want to do. New here? Start with the
[project README](../README.md), then the [user guide](USER-GUIDE.md).

## Use RAST

| Guide | What it covers |
| --- | --- |
| [User guide](USER-GUIDE.md) | Your first sign-in, the desktop, File Station, Mail, App Center, RAST AI, WordCraft and PdfCraft, Terminal, Control Panel |

## Run a RAST server

| Guide | What it covers |
| --- | --- |
| [Installation](INSTALL.md) | The installer and its flags, reverse proxies (nginx, Caddy, Cloudflare Tunnel), pinning a release, provenance checks, uninstalling |
| [Compatibility](COMPATIBILITY.md) | Supported Linux distributions, CPU architectures and glibc versions |
| [Configuration](CONFIGURATION.md) | Every `rast.toml` setting and its `RAST_*` environment variable |
| [Operations](OPERATIONS.md) | Services and logs, monitoring, backup and restore, updates, rollback, accounts and sessions |
| [Automatic deployment](DEPLOY.md) | Deploy every merge to `main` to your server through a self-hosted GitHub runner |
| [Mail](MAIL.md) | Mail on your own domain: receiving, sending, DNS records |
| [MySQL and phpMyAdmin](MYSQL.md) | Each account's own MySQL server and phpMyAdmin from App Center: how RAST runs them, the API |
| [Terminal](TERMINAL.md) | Root shells for administrators, sandboxed shells for others, the root helper |
| [Command line](CLI.md) | `rast` in VS Code's terminal and for AI programs: what it reaches, what the person is asked, an app package's commands |
| [VS Code](VSCODE.md) | VS Code (code-server) from App Center: who can use it, its sandbox, updates, safety notes |
| [RAST Code](RAST-CODE.md) | RAST Pro's code editor: who can use it, its server program and sandbox |
| [Wallpapers](WALLPAPERS.md) | The bundled wallpapers and their licences |

## Build apps for RAST

| Guide | What it covers |
| --- | --- |
| [App packages](APP-PACKAGES.md) | Packages for App Center: the manifest, windows, web page apps (Craft apps), the host API, server programs |
| [HTTP API](API.md) | Every route of RAST's API |
| [Realtime events](REALTIME.md) | The live event stream and each event |
| [Package icons](PACKAGE-ICONS.md) | Icons for runtimes, apps and the catalog |
| [App Center's pictures](APP-CENTER-PICTURES.md) | What apps, tools and components look like, and how to add a picture |
| [`rast-package.schema.json`](rast-package.schema.json) | JSON Schema of a package manifest |
| [Example app](example-app/) | A tiny Docker Compose app and a script that deploys it through the API |
| [rast-packages](https://github.com/Enricko/rast-packages) | The official catalog: runtimes, RAST AI and the Craft apps |

## Work on RAST itself

| Guide | What it covers |
| --- | --- |
| [Architecture](ARCHITECTURE.md) | How the server, worker, root helper, frontend and database fit together |
| [Access policy](GROUPS.md) | How users, groups and rules decide access (implementation contract) |
| [RAST Browser design](BROWSER-DESIGN.md) | Chrome on the server streamed into a window: the pipeline, measured latency, security rules and the parity checklist (phase 0) |
| [Repository stats](REPO-STATS.md) | The README's traffic badges |
| [Third-party licenses](THIRD-PARTY-LICENSES.md) | Licences of every dependency |

## Security and releases

| Document | What it covers |
| --- | --- |
| [Security policy](../SECURITY.md) | How to report a vulnerability |
| [Security audit remediation](../security-audit-remediation.md) | RAST's first security audit and how each finding was fixed (0.12.0) |
| [Changelog](../CHANGELOG.md) | What changed in every release |

## Design notes from earlier versions

Records written while building earlier releases. They explain why things
are the way they are; the guides above describe RAST as it is now.

| Note | From |
| --- | --- |
| [Audit and hardening](audit-hardening-handoff.md) | The 0.3.0 audit and its verification suite |
| [Desktop reliability](desktop-reliability-handoff.md) | Desktop work after 0.3.0 |
| [Users and groups](user-groups-handoff.md) | How groups and access rules were built |
| [Package Center](package-center-handoff.md) | How App Center (then Package Center) was built, as of 0.7.0 |
