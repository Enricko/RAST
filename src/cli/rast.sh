#!/bin/sh
# RAST's command line in a workspace: passes the command on to RAST, which
# does it as the account whose workspace this is. RAST says what there is
# (`rast help`), so this file knows no command.
socket=/run/rast-cli/rast.sock
if [ ! -S "$socket" ]; then
    echo "rast: RAST does not answer in this workspace yet; try again in a moment" >&2
    exit 69
fi
answer=$(mktemp) || exit 1
trap 'rm -f "$answer"' EXIT
trap 'exit 130' INT TERM
# Whose pointer it is on the person's desktop: a name, not a proof.
agent=
[ -z "$CLAUDECODE" ] || agent=claude
[ -z "$CODEX_THREAD_ID$CODEX_SANDBOX" ] || agent=codex
code=$({
    printf '%s\0' "$PWD" "$#" "$@"
    # `-` stands for what is piped in.
    for word in "$@"; do
        if [ "$word" = - ]; then
            cat
            break
        fi
    done
} | curl -sS --unix-socket "$socket" -H 'Expect:' -H "X-Agent: $agent" -o "$answer" -w '%{http_code}' \
    --data-binary @- http://rast/run 2>/dev/null)
case $code in
200) cat "$answer" ;;
400) cat "$answer" >&2; exit 2 ;;
403) cat "$answer" >&2; exit 77 ;;
408) cat "$answer" >&2; exit 75 ;;
000 | '') echo "rast: RAST is restarting; try again in a moment" >&2; exit 69 ;;
*) cat "$answer" >&2; exit 1 ;;
esac
