#!/bin/sh
# RAST: install Docker Engine with the compose v2 plugin, then set up
# rast-worker.service and turn the Docker app on in RAST's configuration.
#
# App Center (src/packages/docker_engine.rs) writes this file and the worker
# unit next to it into /run/rast-docker-setup, and the root terminal helper
# runs it in a systemd unit of its own (rast-component-docker), so a slow
# download is not cut short and a restart of RAST does not stop it.
#
# Arguments (validated by RAST: plain tokens and absolute paths only):
#   FLAVOR         ubuntu | debian | fedora | el | opensuse | arch | unknown
#   OS_ID          the ID from /etc/os-release
#   SERVER_UID     uid of the RAST web server (the only peer the worker takes)
#   CONFIG         RAST's configuration file
#   DATA_DIR       RAST's data directory
#   WORKER_SOCKET  where rast-worker.service listens
#
# Nothing is removed. Docker that is already there is kept as it is; only
# what is missing is added. Every refusal prints one "E: " line.

set -u
PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
export PATH
umask 022

[ "$#" -eq 6 ] || { echo "E: the Docker setup needs 6 arguments"; exit 2; }
FLAVOR=$1
OS_ID=$2
SERVER_UID=$3
CONFIG=$4
DATA_DIR=$5
WORKER_SOCKET=$6
HERE=$(dirname "$0")

UNIT_DIR=/etc/systemd/system
WORKER_DROPIN_DIR=$UNIT_DIR/rast-worker.service.d
DOCKER_SOCKET=/var/run/docker.sock
# Docker's signing key for its package repositories (docs.docker.com).
DOCKER_KEY_FINGERPRINT=9DC858229FC7DD38854AE2D88D81803C0EBFCD88

say() { printf 'RAST: %s\n' "$*"; }
die() {
    printf 'E: %s\n' "$*"
    exit 1
}

have_engine() { command -v docker >/dev/null 2>&1 && command -v dockerd >/dev/null 2>&1; }
have_compose() { command -v docker >/dev/null 2>&1 && docker compose version >/dev/null 2>&1; }

# --------------------------------------------------------------- apt (Debian)

apt_install() {
    apt-get install -y -q -o DPkg::Lock::Timeout=600 "$@"
}

# The version apt would install, empty when there is none.
apt_candidate() {
    _c=$(apt-cache policy "$1" 2>/dev/null | awk '/Candidate:/ { print $2; exit }')
    [ "$_c" = "(none)" ] && _c=""
    printf '%s' "$_c"
}

# Docker's own apt repository (https://docs.docker.com/engine/install/).
docker_repo_apt() {
    _distro=$1
    # shellcheck disable=SC1091
    _codename=$(. /etc/os-release && printf '%s' "${UBUNTU_CODENAME:-${VERSION_CODENAME:-}}")
    if [ -f /etc/apt/sources.list.d/docker.list ] || [ -f /etc/apt/sources.list.d/docker.sources ]; then
        say "Docker's apt repository is set up already"
    else
        say "Adding Docker's apt repository for $_distro"
        apt_install ca-certificates curl || die "apt could not install curl and ca-certificates"
        install -m 0755 -d /etc/apt/keyrings
        curl -fsSL "https://download.docker.com/linux/$_distro/gpg" -o /etc/apt/keyrings/docker.asc.new ||
            die "could not download Docker's signing key from download.docker.com"
        if command -v gpg >/dev/null 2>&1; then
            _fpr=$(gpg --batch --with-colons --show-keys /etc/apt/keyrings/docker.asc.new 2>/dev/null |
                awk -F: '$1 == "fpr" { print $10; exit }')
            if [ "$_fpr" != "$DOCKER_KEY_FINGERPRINT" ]; then
                rm -f /etc/apt/keyrings/docker.asc.new
                die "Docker's signing key has an unexpected fingerprint (${_fpr:-none}); nothing was added"
            fi
        fi
        chmod a+r /etc/apt/keyrings/docker.asc.new
        mv -f /etc/apt/keyrings/docker.asc.new /etc/apt/keyrings/docker.asc
        [ -n "$_codename" ] || die "/etc/os-release names no release codename for Docker's repository"
        _arch=$(dpkg --print-architecture)
        printf 'Types: deb\nURIs: https://download.docker.com/linux/%s\nSuites: %s\nComponents: stable\nArchitectures: %s\nSigned-By: /etc/apt/keyrings/docker.asc\n' \
            "$_distro" "$_codename" "$_arch" >/etc/apt/sources.list.d/docker.sources
    fi
    apt-get update -q || die "apt could not read Docker's repository (does Docker support $_distro ${_codename:-this release} yet?)"
}

engine_apt() {
    apt-get update -q || say "apt-get update reported a problem; trying with the lists there are"
    if [ "$FLAVOR" = ubuntu ] && [ -n "$(apt_candidate docker.io)" ] && [ -n "$(apt_candidate docker-compose-v2)" ]; then
        say "Installing docker.io and docker-compose-v2 from Ubuntu's archive"
        apt_install docker.io docker-compose-v2 || die "apt could not install docker.io and docker-compose-v2"
    else
        docker_repo_apt "$FLAVOR"
        say "Installing Docker Engine from Docker's repository"
        apt_install docker-ce docker-ce-cli containerd.io docker-buildx-plugin docker-compose-plugin ||
            die "apt could not install Docker Engine from Docker's repository"
    fi
}

compose_apt() {
    apt-get update -q || true
    if dpkg -s docker-ce >/dev/null 2>&1 && [ -n "$(apt_candidate docker-compose-plugin)" ]; then
        apt_install docker-compose-plugin && have_compose && return 0
    fi
    if [ -n "$(apt_candidate docker-compose-v2)" ]; then
        apt_install docker-compose-v2 && have_compose && return 0
    fi
    # Debian 13 ships compose v2 as docker-compose; Debian 12's is v1 (no plugin).
    case $(apt_candidate docker-compose) in
        2.* | 1:2.*) apt_install docker-compose && have_compose && return 0 ;;
    esac
    case $FLAVOR in
        ubuntu | debian)
            docker_repo_apt "$FLAVOR"
            apt_install docker-compose-plugin && have_compose && return 0
            ;;
    esac
    return 1
}

# ------------------------------------------------------- dnf (Fedora, RHEL)

docker_repo_dnf() {
    case $FLAVOR in
        fedora) _repo=fedora ;;
        *) if [ "$OS_ID" = rhel ]; then _repo=rhel; else _repo=centos; fi ;;
    esac
    if [ -f /etc/yum.repos.d/docker-ce.repo ]; then
        say "Docker's dnf repository is set up already"
        return 0
    fi
    say "Adding Docker's dnf repository ($_repo)"
    command -v curl >/dev/null 2>&1 || dnf -y install curl || die "dnf could not install curl"
    curl -fsSL "https://download.docker.com/linux/$_repo/docker-ce.repo" -o /etc/yum.repos.d/docker-ce.repo.new ||
        die "could not download Docker's repository file from download.docker.com"
    mv -f /etc/yum.repos.d/docker-ce.repo.new /etc/yum.repos.d/docker-ce.repo
}

engine_dnf() {
    docker_repo_dnf
    say "Installing Docker Engine from Docker's repository"
    dnf -y install docker-ce docker-ce-cli containerd.io docker-buildx-plugin docker-compose-plugin ||
        die "dnf could not install Docker Engine (podman-docker or runc from the distribution may conflict; remove them first)"
}

compose_dnf() {
    if rpm -q docker-ce >/dev/null 2>&1; then
        docker_repo_dnf
        dnf -y install docker-compose-plugin && have_compose && return 0
    fi
    dnf -y install docker-compose && have_compose && return 0
    return 1
}

# ------------------------------------------------- zypper, pacman (best effort)

engine_zypper() {
    say "Installing docker and docker-compose with zypper"
    zypper --non-interactive install docker docker-compose || die "zypper could not install docker and docker-compose"
}

compose_zypper() { zypper --non-interactive install docker-compose && have_compose; }

engine_pacman() {
    say "Installing docker and docker-compose with pacman"
    pacman -S --needed --noconfirm docker docker-compose ||
        die "pacman could not install docker and docker-compose; update the server (pacman -Syu), then Install again"
}

compose_pacman() { pacman -S --needed --noconfirm docker-compose && have_compose; }

# ------------------------------------------------------------------- Docker

if have_engine; then
    say "Docker Engine is installed already: $(docker --version 2>/dev/null)"
else
    case $FLAVOR in
        ubuntu | debian) engine_apt ;;
        fedora | el) engine_dnf ;;
        opensuse) engine_zypper ;;
        arch) engine_pacman ;;
        *) die "RAST installs Docker on Ubuntu, Debian, Fedora, the RHEL family, openSUSE and Arch; install Docker Engine with the compose plugin by hand on $OS_ID, then Install again" ;;
    esac
    have_engine || die "Docker Engine is still missing after the install"
fi

if have_compose; then
    say "Docker Compose is installed already: $(docker compose version 2>/dev/null)"
else
    say "Adding the Docker Compose v2 plugin"
    case $FLAVOR in
        ubuntu | debian) compose_apt ;;
        fedora | el) compose_dnf ;;
        opensuse) compose_zypper ;;
        arch) compose_pacman ;;
        *) false ;;
    esac || die "could not add the Docker Compose v2 plugin (docker compose); install it by hand, then Install again"
fi

getent group docker >/dev/null 2>&1 || groupadd --system docker || die "could not create the docker group"

say "Starting docker.service"
systemctl daemon-reload
systemctl enable --now docker.service || die "docker.service did not start: $(journalctl -u docker.service -n 1 -o cat --no-pager 2>/dev/null)"
_i=0
while [ ! -S "$DOCKER_SOCKET" ] && [ "$_i" -lt 30 ]; do
    sleep 1
    _i=$((_i + 1))
done
[ -S "$DOCKER_SOCKET" ] || die "docker.service runs but $DOCKER_SOCKET did not appear"

# ------------------------------------------------------------- rast-worker

say "Setting up rast-worker.service"
getent group rast >/dev/null 2>&1 ||
    die "the rast group is missing; set up the worker as docs/INSTALL.md shows"
if ! id rast-worker >/dev/null 2>&1; then
    _nologin=""
    for _candidate in /usr/sbin/nologin /sbin/nologin /usr/bin/nologin /bin/false; do
        if [ -x "$_candidate" ]; then
            _nologin=$_candidate
            break
        fi
    done
    [ -n "$_nologin" ] || die "no nologin shell for the rast-worker account"
    useradd --system --gid rast --home-dir /nonexistent --no-create-home \
        --shell "$_nologin" --comment "RAST Docker worker" rast-worker ||
        die "could not create the rast-worker account"
fi
[ "$(id -gn rast-worker)" = rast ] || usermod -g rast rast-worker || die "could not set rast-worker's group to rast"
if ! id -nG rast-worker | tr ' ' '\n' | grep -qx docker; then
    usermod -aG docker rast-worker || die "could not add rast-worker to the docker group"
fi

# The worker's sandbox makes the apps folder writable; it has to exist.
[ -d "$DATA_DIR/apps" ] || install -d -m 0750 -o rast -g rast "$DATA_DIR/apps"

if [ ! -f "$UNIT_DIR/rast-worker.service" ]; then
    install -m 0644 -o root -g root "$HERE/rast-worker.service" "$UNIT_DIR/rast-worker.service" ||
        die "could not write $UNIT_DIR/rast-worker.service"
fi
install -d -m 0755 "$WORKER_DROPIN_DIR"
printf '[Service]\n# Written by RAST App Center: accept only the rast web server uid.\nEnvironment=RAST_WORKER_ALLOWED_UID=%s\n' \
    "$SERVER_UID" >"$WORKER_DROPIN_DIR/20-peer-uid.conf"
if [ "$DATA_DIR" != /var/lib/rast ]; then
    printf '[Service]\n# Written by RAST App Center: custom data directory.\nReadWritePaths=\nReadWritePaths=%s/apps\n' \
        "$DATA_DIR" >"$WORKER_DROPIN_DIR/10-rast-paths.conf"
fi
if [ "$CONFIG" != /etc/rast/rast.toml ]; then
    printf '[Service]\n# Written by RAST App Center: custom configuration file.\nEnvironment=RAST_CONFIG=%s\n' \
        "$CONFIG" >"$WORKER_DROPIN_DIR/30-config.conf"
fi

# Turn the Docker app on (read at startup; RAST restarts after this job).
if grep -Eq '^[[:space:]]*docker_enabled[[:space:]]*=[[:space:]]*true[[:space:]]*(#.*)?$' "$CONFIG"; then
    say "docker_enabled is on already in $CONFIG"
else
    say "Turning on docker_enabled in $CONFIG"
    _tmp=$(mktemp "$HERE/config.XXXXXX") || die "could not make a temporary file"
    if grep -Eq '^[[:space:]]*docker_enabled[[:space:]]*=' "$CONFIG"; then
        sed -E 's/^[[:space:]]*docker_enabled[[:space:]]*=.*/docker_enabled = true/' "$CONFIG" >"$_tmp"
    else
        # A top-level key goes before any [table] header: put it first.
        { printf 'docker_enabled = true\n'; cat "$CONFIG"; } >"$_tmp"
    fi || die "could not change $CONFIG"
    # Same file (owner, group and mode stay as they are).
    cat "$_tmp" >"$CONFIG" || die "could not write $CONFIG"
    rm -f "$_tmp"
fi

systemctl daemon-reload
systemctl enable rast-worker.service || die "could not enable rast-worker.service"
systemctl restart rast-worker.service ||
    die "rast-worker.service did not start: $(journalctl -u rast-worker.service -n 1 -o cat --no-pager 2>/dev/null)"
_i=0
while [ ! -S "$WORKER_SOCKET" ] && [ "$_i" -lt 30 ]; do
    sleep 1
    _i=$((_i + 1))
done
[ -S "$WORKER_SOCKET" ] ||
    die "rast-worker.service did not open $WORKER_SOCKET: $(journalctl -u rast-worker.service -n 1 -o cat --no-pager 2>/dev/null)"

say "Docker is ready"
