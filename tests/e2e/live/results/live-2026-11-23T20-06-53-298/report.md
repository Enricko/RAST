# RAST live production verification — native Linux apps

- Target: https://desktop.lufria.tech
- Ran at: 2026-11-23T20:08:24.261Z
- Duration: 91.0 s
- Checks: **1 passed, 5 failed, 0 skipped**

## Checks

| Check | Result | Detail |
|---|---|---|
| prod.health — production /healthz answers 200 | **PASS** | HTTP 200 |
| prod.login.alice — t-alice signs in through the real form | **FAIL** | page.waitForSelector: Timeout 90000ms exceeded.
Call log:
  - waiting for locator('.taskbar') to be visible
 |
| cleanup.leftover-windows — no leftover native app window from earlier runs | **FAIL** | Cannot read properties of null (reading 'page') |
| 01.launch.applications — open Google Chrome from the Applications menu | **FAIL** | Cannot read properties of null (reading 'page') |
| 02.reset — close the Applications-launched window first | **FAIL** | Cannot read properties of null (reading 'page') |
| 05.session-url — t-alice's session viewer URL is available | **FAIL** | Cannot read properties of null (reading 'page') |

## Metrics

| Metric | Value | Unit |
|---|---|---|

## Phases

| Phase | Status | Duration |
|---|---|---|
| 00-preflight — Production reachability, version and native app availability | **ABORTED** | 90.9 s |
| 01-native-window — Applications -> Google Chrome becomes one adopted native window | **ABORTED** | 0.0 s |
| 02-appcenter — App Center tile launch; closing App Center keeps the app window | **ABORTED** | 0.0 s |
| 03-multiwindow — Ctrl+N gives a second independent window; taskbar, drag, resize, minimize, maximize, close | **FAIL** | 0.0 s |
| 04-refresh — Page reload re-adopts the same windows without duplicating processes | **FAIL** | 0.0 s |
| 05-isolation — Another signed-in user (and anonymous) cannot open t-alice's session URL | **ABORTED** | 0.0 s |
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

- **cleanup.leftover-windows** no leftover native app window from earlier runs: Cannot read properties of null (reading 'page')
- **01.launch.applications** open Google Chrome from the Applications menu: Cannot read properties of null (reading 'page')
- **01-native-window** Applications -> Google Chrome becomes one adopted native window: 01.launch.applications: Cannot read properties of null (reading 'page')
- **02.reset** close the Applications-launched window first: Cannot read properties of null (reading 'page')
- **02-appcenter** App Center tile launch; closing App Center keeps the app window: 02.reset: Cannot read properties of null (reading 'page')
- **03-multiwindow** Ctrl+N gives a second independent window; taskbar, drag, resize, minimize, maximize, close: Cannot read properties of null (reading 'page')
- **04-refresh** Page reload re-adopts the same windows without duplicating processes: Cannot read properties of null (reading 'me')
- **05.session-url** t-alice's session viewer URL is available: Cannot read properties of null (reading 'page')
- **05-isolation** Another signed-in user (and anonymous) cannot open t-alice's session URL: 05.session-url: Cannot read properties of null (reading 'page')
- **06-metrics** Collect session metrics and write the JSON/markdown report: Cannot read properties of null (reading 'me')
