# RAST: run the SQL in $RAST_SQL on the MySQL or MariaDB this server runs by
# itself, signed in as its administrator.
#
# RAST hands this text to the root helper (src/server_mysql/mod.rs), whose
# shell runs it: plain POSIX sh. The SQL comes in the environment, because
# every account of the server can read command lines. Rows go to stdout,
# separated by tabs. Exit codes of its own: 64 no SQL came (an older helper),
# 65 root cannot sign in, 66 no client program; any other is the client's,
# with its message on stderr.

PATH=/usr/sbin:/usr/bin:/sbin:/bin
HOME=/root
LC_ALL=C.UTF-8
export PATH HOME LC_ALL

if [ -z "${RAST_SQL:-}" ] || [ -z "${RAST_SOCKET:-}" ]; then exit 64; fi

# MariaDB first: its packages keep `mysql` as a second name.
client=
for name in mariadb mysql; do
    if command -v "$name" >/dev/null 2>&1; then
        client=$name
        break
    fi
done
[ -n "$client" ] || exit 66

# This server's own, whatever /root/.my.cnf says about another one.
sql() {
    "$client" "$@" --host=localhost --protocol=socket --socket="$RAST_SOCKET" \
        --connect-timeout=10 --local-infile=0 --loose-binary-mode \
        --batch --skip-column-names
}
can() { printf 'SELECT 1;\n' | sql "$@" >/dev/null 2>&1; }

# Root by itself (or with /root/.my.cnf), else the account the distribution
# keeps for its own scripts.
set --
if ! can; then
    set -- --defaults-file=/etc/mysql/debian.cnf
    if ! [ -r /etc/mysql/debian.cnf ] || ! can "$@"; then exit 65; fi
fi
printf '%s\n' "$RAST_SQL" | sql "$@"
