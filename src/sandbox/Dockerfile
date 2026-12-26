# The image of Terminal sandboxes (src/sandbox). Built on the server the
# first time a sandbox is needed and tagged with a hash of this file, so a
# changed file means a new image. build-essential gives the C library headers
# and linker files that App Center's Rust and Clang need to build programs.
FROM ubuntu:24.04
ENV DEBIAN_FRONTEND=noninteractive LANG=C.UTF-8
RUN apt-get update \
 && apt-get install -y --no-install-recommends \
      bash-completion build-essential ca-certificates curl file git htop jq \
      less make nano openssh-client pkg-config procps python3 python3-pip \
      python3-venv rsync sqlite3 tmux tree unzip vim-tiny wget xz-utils zip \
 && rm -rf /var/lib/apt/lists/* \
 && (userdel -r ubuntu 2>/dev/null || true)
# What Chromium and Firefox need to run (Playwright's own lists for Ubuntu
# 24.04, with Xvfb and fonts): browsers that Playwright, Puppeteer and others
# download into a home folder start in every account's terminals and editors.
RUN apt-get update \
 && apt-get install -y --no-install-recommends \
      fonts-freefont-ttf fonts-ipafont-gothic fonts-liberation \
      fonts-noto-color-emoji fonts-tlwg-loma-otf fonts-unifont \
      fonts-wqy-zenhei libasound2t64 libatk-bridge2.0-0t64 libatk1.0-0t64 \
      libatspi2.0-0t64 libcairo-gobject2 libcairo2 libcups2t64 libdbus-1-3 \
      libdrm2 libfontconfig1 libfreetype6 libgbm1 libgdk-pixbuf-2.0-0 \
      libglib2.0-0t64 libgtk-3-0t64 libnspr4 libnss3 libpango-1.0-0 \
      libpangocairo-1.0-0 libx11-6 libx11-xcb1 libxcb-shm0 libxcb1 \
      libxcomposite1 libxcursor1 libxdamage1 libxext6 libxfixes3 libxi6 \
      libxkbcommon0 libxrandr2 libxrender1 xauth xfonts-cyrillic \
      xfonts-scalable xvfb \
 && rm -rf /var/lib/apt/lists/*
RUN printf '%s\n' \
      '# RAST Terminal sandbox: App Center runtimes first (imported ones last), a coloured prompt.' \
      'if [ -d "${RAST_PACKAGES_BIN:-}" ]; then PATH="$RAST_PACKAGES_BIN:$PATH"; export PATH; fi' \
      'if [ -d "${RAST_PACKAGES_IMPORTED_BIN:-}" ]; then PATH="$PATH:$RAST_PACKAGES_IMPORTED_BIN"; export PATH; fi' \
      'if [ -n "${BASH_VERSION:-}" ] && [ -n "${PS1:-}" ]; then' \
      '  PS1='"'"'\[\e[1;32m\]\u@rast\[\e[0m\]:\[\e[1;34m\]\w\[\e[0m\]\$ '"'"'' \
      'fi' > /etc/profile.d/zz-rast.sh
# No one is root here, so `sudo` and `apt-get` answer for installers: packages
# the image has count as installed (`npx playwright install-deps` goes on
# instead of asking for root's password), others are named.
RUN printf '%s\n' \
      '#!/bin/sh' \
      '# RAST: the system of these terminals comes with RAST, read-only and the same for every account.' \
      '# Asked for packages it has, this answers so that installers go on; the real command does the rest.' \
      'real=/usr/bin/${0##*/}' \
      '[ "$(id -u)" != 0 ] || exec "$real" "$@"' \
      'verb= want=' \
      'for a in "$@"; do' \
      '  case "$a" in' \
      '    -y|-q|-qq|-yq|-qy|-yqq|-qqy|--yes|--assume-yes|--quiet|--no-install-recommends) ;;' \
      '    -*) exec "$real" "$@" ;;' \
      '    *) if [ -z "$verb" ]; then verb=$a; else want="$want $a"; fi ;;' \
      '  esac' \
      'done' \
      'case "$verb" in' \
      '  update) echo "The package lists of this terminal come with RAST."; exit 0 ;;' \
      '  install) ;;' \
      '  *) exec "$real" "$@" ;;' \
      'esac' \
      'have=" $(dpkg-query -W -f "\${Package}, \${Provides}, " | sed "s/([^)]*)//g; s/[ ,][ ,]*/ /g") "' \
      'missing=' \
      'for p in $want; do' \
      '  p=${p%%[:=]*}' \
      '  case "$have" in *" $p "*) ;; *) missing="$missing $p" ;; esac' \
      'done' \
      'if [ -z "$missing" ]; then echo "Already installed, for every account."; exit 0; fi' \
      'echo "Missing from this terminal:$missing" >&2' \
      'echo "Its system comes with RAST, read-only and the same for every account; App Center adds languages and tools." >&2' \
      'exit 100' \
      > /usr/local/bin/apt-get \
 && printf '%s\n' \
      '#!/bin/sh' \
      '# RAST: everyone works as themselves here. Only asking for system packages goes on, to the apt-get beside this.' \
      'while :; do case "$1" in --) shift; break ;; -E|-H|-n|-S) shift ;; *) break ;; esac; done' \
      '[ "$(id -u)" != 0 ] || exec "$@"' \
      'case "$1 $2 $3" in' \
      '  "apt "*|"apt-get "*|"sh -c apt-get "*) exec "$@" ;;' \
      'esac' \
      'echo "sudo: everyone works as themselves in this terminal, and its system comes with RAST, read-only." >&2' \
      'echo "Administrators change the server itself in the Terminal app; App Center adds languages and tools." >&2' \
      'exit 1' \
      > /usr/local/bin/sudo \
 && chmod 0755 /usr/local/bin/apt-get /usr/local/bin/sudo \
 && ln -s apt-get /usr/local/bin/apt
CMD ["sleep", "infinity"]
