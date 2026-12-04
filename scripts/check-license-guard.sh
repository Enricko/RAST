#!/bin/sh
# Guard the AGPL-3.0 relicensing and the Linux-only CI platform.
#
# RAST was relicensed from MIT to AGPL-3.0-only (releases up to v0.12.0 stay
# MIT, see docs/LEGACY-MIT-LICENSE.md) and dropped its macOS CI job: RAST
# targets Linux/systemd only. This script fails when a change quietly reverts
# any part of that decision. It checks that:
#
#   1. LICENSE is the GNU Affero General Public License, Version 3.
#   2. README.md carries an AGPL license badge and no MIT license badge.
#   3. Cargo.toml declares license = "AGPL-3.0-only", and so does
#      frontend/package.json when it has a license field.
#   4. .github/workflows/ci.yml has no macOS job and no macOS runner.
#   5. docs/LEGACY-MIT-LICENSE.md and TRADEMARK.md still exist.
#
# Usage:
#   scripts/check-license-guard.sh    # from anywhere inside the repository
#
# Every violation is reported (the script does not stop at the first one);
# exits 1 if any check failed, 0 when the licensing decision is intact.

set -eu

ROOT=$(cd -- "$(dirname -- "$0")/.." && pwd)
cd -- "$ROOT"

failures=0

fail() {
    printf 'license-guard: FAIL: %s\n' "$1" >&2
    failures=$((failures + 1))
}

# 1. LICENSE must be the official AGPL v3 text.
if [ ! -f LICENSE ]; then
    fail "LICENSE is missing from the repository root"
else
    first_line=$(head -n 1 LICENSE)
    case $first_line in
        *"GNU AFFERO GENERAL PUBLIC LICENSE"*) ;;
        *) fail "LICENSE first line is not the GNU AFFERO GENERAL PUBLIC LICENSE title" ;;
    esac
    if ! grep -q 'Version 3' LICENSE; then
        fail 'LICENSE does not state "Version 3" (expected AGPL v3)'
    fi
fi

# 2. README badge: AGPL present, MIT absent. Matches shields.io badge URLs
# (badge/license-AGPL--3.0) and badge alt text ("License: AGPL-3.0") alike.
if [ ! -f README.md ]; then
    fail "README.md is missing from the repository root"
else
    if ! grep -qiE 'license[:-][[:space:]_]*AGPL' README.md; then
        fail 'README.md has no AGPL license badge (expected e.g. "License: AGPL-3.0")'
    fi
    if grep -qiE 'license[:-][[:space:]_]*MIT' README.md; then
        fail 'README.md carries a MIT license badge (relicensing reverted?)'
    fi
fi

# 3. Declared licenses: Cargo.toml [package] and frontend/package.json.
if [ ! -f Cargo.toml ]; then
    fail "Cargo.toml is missing from the repository root"
else
    cargo_license=$(sed -n '/^\[package\]/,/^\[/p' Cargo.toml |
        sed -n 's/^[[:space:]]*license[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p')
    if [ "$cargo_license" != "AGPL-3.0-only" ]; then
        fail "Cargo.toml [package] license is \"${cargo_license:-<missing>}\", expected \"AGPL-3.0-only\""
    fi
fi

if [ -f frontend/package.json ] && grep -q '"license"[[:space:]]*:' frontend/package.json; then
    frontend_license=$(sed -n 's/.*"license"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' frontend/package.json)
    if [ "$frontend_license" != "AGPL-3.0-only" ]; then
        fail "frontend/package.json license is \"${frontend_license:-<missing>}\", expected \"AGPL-3.0-only\""
    fi
fi

# 4. CI must stay Linux-only: no macOS job, no macOS runner.
CI_WORKFLOW=.github/workflows/ci.yml
if [ ! -f "$CI_WORKFLOW" ]; then
    fail "$CI_WORKFLOW is missing"
else
    if grep -qE '^  macos:' "$CI_WORKFLOW"; then
        fail "$CI_WORKFLOW defines a macOS job again (line matching ^  macos:)"
    fi
    if grep -q 'runs-on: macos-' "$CI_WORKFLOW"; then
        fail "$CI_WORKFLOW uses a macOS runner (runs-on: macos-)"
    fi
fi

# 5. Documents that record the relicensing decision must not disappear.
for required in docs/LEGACY-MIT-LICENSE.md TRADEMARK.md; do
    if [ ! -f "$required" ]; then
        fail "$required is missing (required by the AGPL relicensing decision)"
    fi
done

if [ "$failures" -ne 0 ]; then
    printf 'license-guard: %d violation(s): the AGPL-3.0 license and Linux-only CI must not be reverted silently.\n' "$failures" >&2
    exit 1
fi

echo "license-guard: OK (AGPL-3.0 licensing and Linux-only CI intact)"
