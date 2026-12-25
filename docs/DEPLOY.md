# Automatic deployment

Deploy every merge to `main` to your own server, with no inbound access to
it. GitHub's self-hosted runner on the server connects out to GitHub, picks up
the **Deploy** workflow ([`.github/workflows/deploy.yml`](../.github/workflows/deploy.yml))
and installs the build. This is for a server that runs RAST from `main`. For
releases, use the update paths in [OPERATIONS.md](OPERATIONS.md#updates).

It is off until you turn it on in [step 6](#6-turn-it-on-and-deploy): without a
runner, every merge would leave a deploy that waits for a day and then fails.

## The pipeline

Every pull request and every push to `main` runs **CI**
([`.github/workflows/ci.yml`](../.github/workflows/ci.yml)). A merge deploys
only when every job passed:

| Stage | Job | Checks |
| --- | --- | --- |
| Lint and format | Installer, scripts and YAML | ShellCheck, `sh -n`/`dash -n`, yamllint, actionlint (workflows and their shell), installer assets in sync, licence inventory |
| Lint and format | Rust lint and tests | `cargo fmt --check`, `cargo clippy -D warnings` |
| Types and tests | Frontend build | `npm test`, `tsc --noEmit`, Vite build |
| Tests | Rust lint and tests | `cargo test --all-targets` |
| Licence | License and platform guard | AGPL-3.0 licence and Linux-only CI unchanged |
| Security | Secrets and dependency audit | gitleaks, `cargo audit`, `cargo deny` (licence allow-list, crates.io only, no wildcards; [`deny.toml`](../deny.toml)), `npm audit --audit-level=high` |
| Security | CodeQL | Static analysis of Rust, TypeScript and the workflows; findings in **Security → Code scanning** |
| Security | Dependency review (pull requests only, once turned on) | Fails a pull request that adds a dependency with a high-severity advisory |
| Build | Release build | Release binaries for x86_64 and aarch64 with the frontend embedded, smoke-tested |
| Deploy | **Deploy** workflow | After CI passes on `main`: backup, install, restart, health check, rollback |

Dependabot ([`.github/dependabot.yml`](../.github/dependabot.yml)) opens one
grouped pull request a week for each of Rust crates, frontend packages and
GitHub Actions. They go through the same pipeline and deploy when you merge
them.

Dependency review needs GitHub's dependency graph. To turn it on, enable
**Settings → Code security → Dependency graph**, then add the repository
variable `DEPENDENCY_REVIEW` with the value `on` in **Settings → Secrets and
variables → Actions → Variables**.

CodeQL reports findings without failing the job. To block merges on them,
add a branch ruleset for `main` in **Settings → Rules** that requires the CI
checks and code scanning results (CodeQL, severity High or higher).

## What happens on a merge

1. **CI** runs for the push to `main`. Its release build job makes
   `rast-linux-x86_64` and `rast-linux-aarch64`, with the frontend embedded.
2. When CI passes, **Deploy** starts. Pull requests, forks and failed CI runs
   never deploy.
3. A GitHub-hosted job checks the CI run (a push to `main` of this
   repository, successful) and passes on its run id and commit.
4. The runner on the server downloads the build for its architecture from that
   CI run, checks its SHA-256 and stages it in
   `/var/lib/rast-deploy/incoming`.
5. The runner runs `sudo /usr/local/sbin/rast-deploy`, which
   ([`scripts/rast-deploy.sh`](../scripts/rast-deploy.sh)):
   - checks that the binary runs on the server and was built from that commit;
   - backs up the database and configuration with the installed binary
     (`rast backup --scope db,config`) into `/var/lib/rast/backups/deploy`,
     keeping the newest 5;
   - keeps the installed binary as `/usr/local/bin/rast.deploy-previous`,
     swaps in the new one and restarts `rast.service` (and
     `rast-worker.service` when it runs);
   - waits up to 60 seconds for `/healthz`. If the new version does not answer,
     it puts the previous binary back and restarts. When the new version has
     already upgraded the database, the previous binary will not open it; the
     job then fails and prints the `rast restore` commands for the backup it
     just took;
   - optionally checks a public URL through your reverse proxy.

A failed deploy fails the workflow run, and GitHub emails you about it. Deploys
run one at a time. A build that is already installed is only health-checked.

Start a deploy by hand from **Actions → Deploy → Run workflow**. It deploys the
newest successful CI run for `main`, or the CI run id you enter.

The server needs no Rust or Node.js, only what the installer already needs
plus `curl` (or `wget`), `sudo` and `runuser` (util-linux).

## One-time setup

Install RAST on the server first with the installer
([INSTALL.md](INSTALL.md)), so that `/usr/local/bin/rast`, `rast.service` and
`/etc/rast/rast.toml` exist. Then, on the server, as an administrator:

### 1. Create the runner account

```bash
sudo useradd --system --create-home --home-dir /var/lib/rast-deploy \
  --shell /bin/bash rast-deploy
sudo install -d -o rast-deploy -g rast-deploy -m 0700 /var/lib/rast-deploy/incoming
```

Do not add this account to the `rast`, `docker` or `sudo` groups.

### 2. Install the deploy command and its sudo rule

From a checkout of this repository at the commit you want (for example
`git clone https://github.com/Enricko/rast /tmp/rast`):

```bash
sudo install -o root -g root -m 0755 /tmp/rast/scripts/rast-deploy.sh /usr/local/sbin/rast-deploy
echo 'rast-deploy ALL=(root) NOPASSWD: /usr/local/sbin/rast-deploy ""' \
  | sudo tee /etc/sudoers.d/rast-deploy > /dev/null
sudo chmod 0440 /etc/sudoers.d/rast-deploy
sudo visudo -c
```

The `""` allows the command with no arguments and nothing else. Read the
script before you install it: it runs as root.

### 3. Settings (only where your server differs)

The defaults match the installer. When yours differ, put the changed lines
in `/etc/rast/deploy.env`, owned by root, mode `0644`:

```bash
sudo install -o root -g root -m 0644 /dev/null /etc/rast/deploy.env
sudoedit /etc/rast/deploy.env
```

| Setting | Default | Meaning |
| --- | --- | --- |
| `RAST_BIN` | `/usr/local/bin/rast` | Installed binary |
| `RAST_CONFIG` | `/etc/rast/rast.toml` | Configuration used for the backup |
| `SERVICE` | `rast.service` | Unit to restart |
| `WORKER_SERVICE` | `rast-worker.service` | Docker helper, restarted only when it runs |
| `SERVICE_USER` | `rast` | Account that owns the data directory |
| `BACKUP_DIR` | `/var/lib/rast/backups/deploy` | Pre-deploy backups (only these are pruned) |
| `KEEP_BACKUPS` | `5` | Pre-deploy backups to keep |
| `HEALTH_URL` | `http://127.0.0.1:8720/healthz` | Local health check; change the port if `bind` differs |
| `HEALTH_TIMEOUT` | `60` | Seconds to wait for it |
| `PUBLIC_HEALTH_URL` | empty | Optional check through the proxy, e.g. `https://desktop.example.com/healthz` |
| `DEPLOY_USER` | `rast-deploy` | Runner account |
| `INCOMING_DIR` | `/var/lib/rast-deploy/incoming` | Staging folder |

These are read by root from this file only, because `sudo` clears the
runner's environment. If you change `INCOMING_DIR`, also set
`RAST_DEPLOY_INCOMING_DIR` to the same path in the runner's `.env` file
(`/var/lib/rast-deploy/actions-runner/.env`) and restart the runner.

### 4. Restrict who can run workflows

The repository is public, and a self-hosted runner runs whatever job reaches
it. In **Settings → Actions → General → Approval for running fork pull request
workflows from contributors**, choose **Require approval for all external
contributors**, and never approve a fork pull request that changes
`.github/workflows/` without reading it.

In **Settings → Environments**, create **production**, or let the first Deploy
run create it. There, set **Deployment branches and tags** to
**Selected branches and tags** with the rule `main`.

### 5. Install the runner

In **Settings → Actions → Runners → New self-hosted runner**, choose Linux and
your architecture. Run the commands that page shows **as the runner account**,
in its home folder:

```bash
sudo -iu rast-deploy
mkdir actions-runner && cd actions-runner
# the download and checksum commands from the GitHub page
./config.sh --url https://github.com/Enricko/rast --token <token from the page> \
  --name "$(hostname)" --labels rast-deploy --unattended
exit
```

Then start it as a service that runs as that account:

```bash
cd /var/lib/rast-deploy/actions-runner
sudo ./svc.sh install rast-deploy
sudo ./svc.sh start
```

The runner now shows as **Idle** on the Runners page.

### 6. Turn it on, and deploy

When the runner shows as Idle, add the repository variable `DEPLOY` with the
value `on` in **Settings → Secrets and variables → Actions → Variables**, and
make sure **Actions → Deploy** is enabled. Remove the variable to stop deploying.

Run **Actions → Deploy → Run workflow** on `main`, or merge to `main`. Follow
it in the run's log, or on the server with
`sudo journalctl -u rast.service -f`.

## Updating the deploy command

The workflow never changes `/usr/local/sbin/rast-deploy`: a change to
`scripts/rast-deploy.sh` reaches the server only when you install it again
with step 2. This keeps the runner from changing what runs as root.

## Security notes

- The runner account can stage any binary and have it installed, and RAST
  runs parts of itself as root (`rast update`, the root terminal helper). In
  effect, anyone who can push to `main` or run a workflow on this runner can
  run code as root on the server. Keep push access to the repository small,
  and protect `main` with required CI checks.
- The runner account itself gets no other privileges: it is not in `sudo`,
  `rast` or `docker`, and its sudo rule allows one command with no arguments.
- Pre-deploy backups contain `secret.key` (the `config` scope). They stay in
  `/var/lib/rast/backups/deploy`, owned by `rast`, mode `0750`.

## Troubleshooting

| Symptom | Cause and fix |
| --- | --- |
| Deploy is skipped | The repository variable `DEPLOY` is not `on` (step 6) |
| Deploy waits for a runner | The runner is offline: `sudo systemctl status 'actions.runner.*'` |
| `sudo: a password is required` | The sudoers rule is missing or the command path differs (step 2) |
| `the new binary does not run on this server` | The server's glibc is older than the build needs; see [COMPATIBILITY.md](COMPATIBILITY.md) |
| `backup failed; nothing was changed` | Run `sudo -u rast rast backup --scope db,config` by hand to see why |
| `does not answer` the public URL | RAST is healthy locally; check the reverse proxy and its routes |
| Previous version restored | `journalctl -u rast.service` shows why the new one failed |
