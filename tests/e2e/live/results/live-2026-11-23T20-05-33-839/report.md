# RAST live production verification — native Linux apps

- Target: https://desktop.lufria.tech
- Ran at: 2026-11-23T20:07:04.884Z
- Duration: 91.0 s
- Checks: **1 passed, 1 failed, 0 skipped**

## Checks

| Check | Result | Detail |
|---|---|---|
| prod.health — production /healthz answers 200 | **PASS** | HTTP 200 |
| prod.login.alice — t-alice signs in through the real form | **FAIL** | page.waitForSelector: Timeout 90000ms exceeded.
Call log:
  - waiting for locator('.taskbar') to be visible
 |

## Metrics

| Metric | Value | Unit |
|---|---|---|

## Phases

| Phase | Status | Duration |
|---|---|---|
| 00-preflight — Production reachability, version and native app availability | **ABORTED** | 90.9 s |
| 06-metrics — Collect session metrics and write the JSON/markdown report | **FAIL** | 0.0 s |

## Screenshots


## Notes

- credentials loaded for users: alice, bob
- target: https://desktop.lufria.tech
- browser: 156.0.8078.4 (headless: true)
- production RAST 0.18.3 (RAST)

## Failures

- **prod.login.alice** t-alice signs in through the real form: page.waitForSelector: Timeout 90000ms exceeded.
Call log:
  - waiting for locator('.taskbar') to be visible

- **00-preflight** Production reachability, version and native app availability: prod.login.alice: page.waitForSelector: Timeout 90000ms exceeded.
Call log:
  - waiting for locator('.taskbar') to be visible

- **06-metrics** Collect session metrics and write the JSON/markdown report: Cannot read properties of null (reading 'me')
