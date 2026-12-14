# MySQL and phpMyAdmin

**MySQL** (package `mysql`, app id `mysql`) and **phpMyAdmin** (package
`phpmyadmin`, app id `phpmyadmin`) are App Center packages: each account's
own MySQL server, and phpMyAdmin for it. What the packages hold and how they
are built is in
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

A server often runs a MySQL or MariaDB already, set up outside RAST. App
Center finds it (`src/packages/host_service.rs`) and shows it as **System** on
the MySQL tile and page, under **Installed** and under **Server**: version,
package, port, whether it runs, and an update apt has ready. A start, a stop
and an update show within a minute.

It stays separate from these packages: the MySQL app makes a new server for
each account, and phpMyAdmin and web apps' databases work with that one. Both
kinds run side by side, as the app's servers use no TCP port.

RAST only looks at the server's own: it reads its program file, dpkg's and
apt's records and the kernel's lists of listening sockets. It opens no
connection to it, and never updates, starts or stops it. Updates come from
the server's package manager, by themselves where automatic updates
(`unattended-upgrades`) are on.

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
