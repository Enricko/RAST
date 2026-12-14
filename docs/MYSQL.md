# MySQL and phpMyAdmin

**MySQL** (package `mysql`, app id `mysql`) and **phpMyAdmin** (package
`phpmyadmin`, app id `phpmyadmin`) are App Center packages: each account's
own MySQL server, and phpMyAdmin for it. App Center also installs and updates
[the one MySQL of the whole server](#the-servers-own-mysql). What the packages
hold and how they are built is in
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

Both run side by side. The rest of this page is about the app.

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

- **Web apps** (Web Apps → Settings → A MySQL database) get a database and a
  user of their own on their owner's server, made by RAST as `root` at a
  deploy. The app connects through a socket RAST opens for it and passes on
  to this one; it sees neither the home folder nor `client.cnf`. A deploy
  switches the owner's MySQL on. See the User Guide's Web Apps section.

## phpMyAdmin

- RAST serves it at `/phpmyadmin/` on its own address, behind RAST's sign-in,
  like VS Code at `/code/`: RAST takes its cookies and sign-in headers off the
  requests it passes on, and a request that changes something must come from
  a page of RAST's own address. phpMyAdmin runs in RAST's window, so it can do
  what the person's own pages can.
- It needs the `mysql` package and access to the MySQL app. Opening it
  switches the account's MySQL on, then starts phpMyAdmin signed in to that
  server as `root` (with the password in `client.cnf`), so it asks for no
  password. It stops 2 minutes after its last window closed; MySQL keeps
  running.
- Changing root's password in phpMyAdmin makes `client.cnf` wrong: the
  person puts the new one there too.

## API

| Method | Path | What |
| --- | --- | --- |
| GET | `/api/mysql/status` | `{installed, version, on, running, socket, clientFile, dataDir, user}` (`running` is `null` when RAST cannot tell) |
| POST | `/api/mysql/start` | switch the caller's MySQL on and start it → `{state:"running", version, socket, …}`, or `{state:"preparing", message}` (try again). Audited as `mysql.start` |
| POST | `/api/mysql/stop` | switch it off and stop it, and phpMyAdmin → `{}` |
| GET | `/api/phpmyadmin/status` | `{installed, version, mysql:{installed, allowed}}` |
| POST | `/api/phpmyadmin/start` | switch MySQL on, start both → `{state:"running", version, url:"/phpmyadmin/"}`, or `{state:"preparing", message}`; 409 without the `mysql` package, 403 without access to MySQL. Audited as `phpmyadmin.start` |
| POST | `/api/phpmyadmin/stop` | stop the caller's phpMyAdmin → `{}` |
| any | `/phpmyadmin/…` | the caller's phpMyAdmin |
