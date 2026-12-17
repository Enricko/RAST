# MySQL and phpMyAdmin

**MySQL** (package `mysql`, app id `mysql`) and **phpMyAdmin** (package
`phpmyadmin`, app id `phpmyadmin`) are App Center packages: each account's
own MySQL server, and phpMyAdmin for it. App Center also installs and updates
[the one MySQL of the whole server](#the-servers-own-mysql).
[Web apps and phpMyAdmin](#web-apps-and-phpmyadmin-on-either-mysql) work with
either one. What the packages hold and how they are built is in
[apps/mysql](https://github.com/Enricko/rast-packages/tree/main/apps/mysql)
and
[apps/phpmyadmin](https://github.com/Enricko/rast-packages/tree/main/apps/phpmyadmin).

Both run the way [VS Code](VSCODE.md#how-it-works) does
(`src/codeserver/program.rs` holds what differs): RAST's Docker worker starts
the package's program in a container with the person's home folder, no
capabilities, a read-only system and no network unless the account is an
administrator's, and RAST serves its Unix socket to that person only. The
limits of Control Panel → **App resources** hold for them.

## The server's own MySQL

App Center treats MySQL like PHP or Python: **Install** and **Update** on its
page are about the one MySQL every account, website and service of the server
uses, root included. It comes from the server's own package sources (apt on
Debian and Ubuntu), runs as the system service `mysql`, and is the one
`sudo mysql` opens.

App Center finds the MySQL or MariaDB a server already runs
(`src/packages/host_service.rs`) and shows it on the MySQL tile and page,
under **Installed** and under **Server**: version, package, port, whether it
runs, and the newer version apt has. A start, a stop and an update show within
a minute. Finding it only reads: its program file, dpkg's and apt's records
and the kernel's lists of listening sockets. A MySQL set up by hand shows too,
and whoever set it up updates it.

Administrators can, with one click each:

- **Install** it on a server without one. It listens on `127.0.0.1:3306`, so
  it is reached from the server itself.
- **Update** it. RAST's root helper runs one fixed script
  (`src/packages/host_service.sh`) in a systemd unit of its own,
  `rast-service-mysql`, so it ends what it began even when RAST restarts:

  1. looks for the newest version in the package sources and downloads it;
  2. lets the new version read this server's settings, so a setting it does
     not take shows before anything changes;
  3. saves every database, account, routine, trigger and event with
     `mysqldump` in `/var/backups/rast-mysql/<time>-<version>.sql.gz`
     (readable by root only) and reads the file back to see that it is whole;
  4. installs the update with apt. Your own settings files stay;
  5. waits until the new version runs, and checks that every database is
     there.

  MySQL is away from step 4 until it has upgraded its tables: usually a few
  minutes, longer on a busy disk. Websites and apps that use it wait for it.

An update stops before it changes anything, with the reason on the page, when
MySQL does not run, when the dump fails, when the backup would leave too
little room, when the package is held (`apt-mark hold`) or when apt wants to
remove something. Where `unattended-upgrades` is on, updates also arrive by
themselves, and the page says so.

The catalog follows MySQL's own releases every hour. When a newer version is
out and the package sources do not have it yet, the page names it.

### Going back to the backup

MySQL cannot open its tables with an older version again, so the way back is
the file from step 3. To bring one database back as it was:

```sh
sudo zcat /var/backups/rast-mysql/FILE.sql.gz | sudo mysql --one-database NAME
```

It replaces the tables of `NAME` and leaves the other databases alone. RAST
keeps every backup; remove the ones you no longer need.

### One MySQL for the server, or one for each account

| | For the whole server | For each account (the app) |
| --- | --- | --- |
| Who uses it | every account, website and service | the one account it belongs to |
| Where it runs | on the server, as `mysql.service` | in a container of the account's, while it is switched on |
| Databases | `/var/lib/mysql` | `~/.local/share/rast-mysql/` |
| Reached at | `127.0.0.1:3306`, `/run/mysqld/mysqld.sock` | its socket in the home folder |
| Good for | websites and services that must always run | trying things out |

Both run side by side, and their databases are apart.

## Web apps and phpMyAdmin on either MySQL

Administrators choose which MySQL a web app and their phpMyAdmin use:

| | Your own MySQL | This server's MySQL |
| --- | --- | --- |
| What it is | the account's server from the MySQL app | the one `sudo mysql` opens |
| A web app's database | Web Apps → the app → **Database** | the same place |
| phpMyAdmin | the first choice at the top of its window | the second one |
| Who may | whoever may use Web Apps, or phpMyAdmin | administrators |

**RAST needs no password of the server's MySQL.** What takes its administrator
goes through RAST's root helper (the one of Terminal, `rast-terminal.service`),
which signs in the way `sudo mysql` does and runs SQL RAST made out of checked
names only (`src/server_mysql/`). A server whose root has a password keeps it
in `/root/.my.cnf`. Accounts and databases that were there before stay as
they are.

### A web app's database

- The next deployment makes the database when it is not there (`web_<name>`),
  or uses the one you chose, `orders` for example. The app gets a MySQL user
  of its own, `web_<name>_<6 letters>`, with a password RAST made, which may
  use that one database and nothing else.
- The app gets `DB_CONNECTION`, `DB_HOST`, `DB_PORT`, `DB_SOCKET`,
  `DB_DATABASE`, `DB_USERNAME`, `DB_PASSWORD` and `DATABASE_URL`. A variable
  of the same name in **Variables** goes first.
- It connects to `/run/mysqld/mysqld.sock`, a socket of RAST's for this app
  that passes each connection on to the MySQL server. When MySQL restarts
  (an update, for one), the app connects again through the same socket.
- Each deployment keeps the database it was made with: going back to an older
  one brings its database back. Choosing another MySQL or database leaves the
  data where it is; to take it along, export it in phpMyAdmin and import it
  there.
- Once a new deployment has proved itself (two minutes), a user on the
  server's MySQL that neither the live deployment nor the settings need is
  locked and removed. When a view, trigger, routine or event runs in its
  name, it stays, locked, so those go on working. Databases always stay, also
  when the app is deleted.

### phpMyAdmin

On the server's MySQL, phpMyAdmin signs in as an account of the
administrator's own, `rast_admin_<number>`, which may do what root may. It
works from that administrator's phpMyAdmin only: RAST makes its password
anew when it is opened there, adds it to the requests it passes on
and keeps it out of the home folder and the browser. Two minutes after the
last phpMyAdmin window closed, RAST locks the account and closes the way in
(with MySQL off at that moment, the account is locked once it runs again).
Audited as `phpmyadmin.server`.

A web app can write in its own database only, and MySQL's defaults let it make
no functions there. Where the binary log is off or
`log_bin_trust_function_creators` is on, it can, and a function behind a view
runs with the rights of whoever opens that view: in phpMyAdmin, and with
`sudo mysql` too.

This takes the phpMyAdmin package 5.2.3.1 or newer.

The rest of this page is about the two apps.

## Who can use them

| | |
| --- | --- |
| Administrators | yes, once they are installed |
| Everyone else | only when an administrator allows **MySQL** (and, for phpMyAdmin, **phpMyAdmin** too) in a group's (or one account's) application rules in Control Panel, like Terminal and VS Code. They are denied by default |

## MySQL

- **One server per account**, with its databases, socket, options and log in
  the account's home folder (`~/.local/share/rast-mysql/`). It listens on that
  socket and on no TCP port, so no other account can reach it.
- **Switched on, not windowed.** The window's switch turns it on and off; it
  keeps running after its window closes, and RAST starts it again after a
  restart (the reaper starts every account that has it switched on, is active
  and may use it). Turning it off stops phpMyAdmin too. RAST gives it 25
  seconds to stop cleanly.
- The first start creates `root@localhost` with a password made up then, kept
  in `~/.local/share/rast-mysql/client.cnf` (readable by the account only).
  Programs in Terminal and VS Code connect with that socket and file.

- **Web apps** can have [their database](#a-web-apps-database) here, made by
  RAST as `root` at a deploy. The app sees neither the home folder nor
  `client.cnf`. A deploy switches the owner's MySQL on.

## phpMyAdmin

- RAST serves it at `/phpmyadmin/` on its own address, behind RAST's sign-in,
  like VS Code at `/code/`: RAST takes its cookies and sign-in headers off the
  requests it passes on, and a request that changes something must come from
  a page of RAST's own address. A link, picture or frame on another site, or
  on a web app's own domain, opens none of its pages. phpMyAdmin runs in
  RAST's window, so it can do what the person's own pages can.
- For the account's own MySQL it needs the `mysql` package and access to the
  MySQL app. Opening it switches the account's MySQL on, then starts
  phpMyAdmin signed in to that server as `root` (with the password in
  `client.cnf`), so it asks for no password. Administrators can open
  [the server's](#phpmyadmin) instead, also without the `mysql` package. It
  stops 2 minutes after its last window closed; MySQL keeps running.
- The package's phpMyAdmin keeps its sessions, templates and temporary files
  in its container, and reads no settings of its own from the home folder. Its
  saved queries, history, designer pages and other features that need tables
  in a database are off (from 5.2.3.1): phpMyAdmin takes such tables from
  any database that is open, and would run what a web app wrote there.
- Changing root's password in phpMyAdmin makes `client.cnf` wrong: the
  person puts the new one there too.

## RAST DB Studio for each account

**RAST DB Studio** (package `rast-db` 0.4.0 and later, app id `db`) runs the
same way for each account given the app: `bin/rast-db serve <socket>` in a
container with the person's home folder (program `dbstudio` in
`src/codeserver/program.rs`), stopped when its window closes. Its part of the
window is **My databases**: connections kept in `~/.local/share/rast-db`,
the account's MySQL connected by itself over its socket, SQLite files and
saved backups in the home folder, and `mysqldump` and `pg_dump` from App
Center's runtimes. Administrators also have **This server**, the package's
app server (`/api/db`), for the server's own databases. Everyone else gets
the app when an administrator allows **RAST DB Studio** in a group's (or one
account's) application rules, and reaches no network from it.


| Method | Path | What |
| --- | --- | --- |
| GET | `/api/mysql/status` | `{installed, version, on, running, socket, clientFile, dataDir, user}` (`running` is `null` when RAST cannot tell) |
| POST | `/api/mysql/start` | switch the caller's MySQL on and start it → `{state:"running", version, socket, …}`, or `{state:"preparing", message}` (try again). Audited as `mysql.start` |
| POST | `/api/mysql/stop` | switch it off and stop it, and a phpMyAdmin that is open on it → `{}` |
| GET | `/api/phpmyadmin/status` | `{installed, version, mysql:{installed, allowed}, servers:[{id, name, version}]}`. `servers` are the ones the caller may open: `account` (their own) and, for administrators, `server` (the server's, while it runs) |
| POST | `/api/phpmyadmin/start` `{server?}` | `account` (the default): switch MySQL on, start both; `server`: start phpMyAdmin with a way to the server's MySQL → `{state:"running", version, server, url:"/phpmyadmin/index.php?server=1"}` (`2` for the server's), or `{state:"preparing", message}`; 409 without that MySQL, 403 without access to it. Audited as `phpmyadmin.start`, and `phpmyadmin.server` for the server's |
| POST | `/api/phpmyadmin/stop` | stop the caller's phpMyAdmin → `{}` |
| any | `/phpmyadmin/…` | the caller's phpMyAdmin |
| GET | `/api/dbstudio/status` | `{installed, version, mine, running, mysql:{installed, allowed, on}}`: `mine` when the installed RAST DB Studio runs for accounts |
| POST | `/api/dbstudio/start` | start the caller's RAST DB Studio → `{state:"running", version, url:"/api/dbstudio/mine"}`, or `{state:"preparing", message}`; 409 before `rast-db` 0.4.0. Audited as `dbstudio.start` |
| POST | `/api/dbstudio/stop` | stop it → `{}` |
| any | `/api/dbstudio/mine/…` | the caller's RAST DB Studio (its own API, below the prefix); changes need the CSRF token |
