# RAST live production verification — native Linux apps

- Target: https://desktop.lufria.tech
- Ran at: 2026-11-23T20:13:01.574Z
- Duration: 16.6 s
- Checks: **28 passed, 1 failed, 1 skipped**

## Checks

| Check | Result | Detail |
|---|---|---|
| prod.health — production /healthz answers 200 | **PASS** | HTTP 200 |
| prod.login.alice — t-alice signs in through the real form | **PASS** | {"context":{"_type":"BrowserContext","_guid":"browser-context@a2c3b200d8c96d77fd7dff009e90ec3b"},"page":{"_type":"Page","_guid":"page@83151468d34c34d439a6bb8b638d6ba8"},"logs":[{"type":"error","text":"Loading the script 'https://static.cloudflareinsights.com/beacon.min.js/vce701823e78c4301a35b7e07294d87301792088814092' violates the following Content Security Policy directive: \"script-src 'self'\" |
| prod.login.bob — t-bob signs in (for the cross-user isolation check) | **PASS** | {"context":{"_type":"BrowserContext","_guid":"browser-context@de07587e5ec4a85160989c17a3031fa7"},"page":{"_type":"Page","_guid":"page@e3369796bd40ee0ef08a55373f170881"},"logs":[{"type":"error","text":"Loading the script 'https://static.cloudflareinsights.com/beacon.min.js/vce701823e78c4301a35b7e07294d87301792088814092' violates the following Content Security Policy directive: \"script-src 'self'\" |
| prod.native.enabled — the server offers the native Linux app API | **PASS** | {"appId":"google-chrome","backend":"native","status":"ready"} |
| prod.native.session-api — GET /api/linux-apps/session answers for t-alice | **PASS** | {"hasSession":true} |
| cleanup.leftover-windows — no leftover native app window from earlier runs | **PASS** | none |
| 01.launch.applications — open Google Chrome from the Applications menu | **PASS** | 1795464770769 |
| 01.window.adopted — exactly one adopted `.linux-native-window` appears | **PASS** | [{"id":"win-2","appId":"linux:google-chrome:4194307","title":"New Tab - Google Chrome","focused":true,"minimized":false,"maximized":false,"rect":{"x":18,"y":44,"width":1447,"height":798},"native":true,"starting":false,"problem":false,"iframeCount":0,"visibleIframes":0,"adopted":[{"wid":"4194307","canvasCount":1,"videoCount":0,"canvases":[{"width":1462,"height":806,"clientWidth":1460,"clientHeight" |
| 01.window.single — exactly one RAST window hosts Chrome (no duplicates) | **PASS** | win-2 |
| 01.window.native-body — the window body is `.linux-native-window` with an adopted remote surface | **PASS** | New Tab - Google Chrome \| wid 4194307 \| canvas 1462x806 |
| 01.window.no-iframe — the app window body contains no iframe (transport stays outside) | **PASS** | 0 iframes |
| 01.window.no-xpra-chrome — no Xpra toolbar/remote-desktop chrome is visible inside the window | **PASS** | no toolbar nodes, Xpra decorations hidden |
| 01.transport.hidden — the single `.linux-native-session-frame` transport iframe is off-screen and outside every window | **PASS** | off-screen at x=-30000 (right=-28280), outside all windows, display:block |
| 01.surface.only-native — no remote viewer surface exists outside the adopted window | **PASS** | all visible canvases/videos are inside the app window |
| 02.appcenter — App Center tile launch path | **SKIP** | App Center is admin-only in RAST 0.18.3 (packages app). t-alice: permissions.apps.packages={"allowed":false,"readOnly":false,"label":"App Center","installed":true}, GET /api/packages -> HTTP 403. Pass RAST_LIVE_ADMIN_USER/RAST_LIVE_ADMIN_PASSWORD to exercise this path with an administrator. |
| 03.ctrl-n — Ctrl+N inside the Chrome window creates a second independent RAST window | **PASS** | win-2,win-3 (new wid 4194311) |
| 03.taskbar — each window has its own taskbar entry | **PASS** | New Tab - Google Chrome \| New Tab - Google Chrome |
| 03.drag — a window can be dragged by its title bar | **PASS** | {"x":12,"y":60,"width":1460,"height":764} -> {"x":-108,"y":130,"width":1460,"height":764} |
| 03.resize — the window resizes and the remote surface follows | **FAIL** | window did not resize ({"x":-108,"y":130,"width":1460,"height":764} -> {"x":-108,"y":130,"width":1460,"height":764}) |
| 03.minimize-restore — the window minimizes and restores | **PASS** | minimized and restored through the taskbar |
| 03.maximize — the window maximizes to the desktop area | **PASS** | 1480x864 |
| 03.close-one — closing one window leaves the other one running | **PASS** | closed win-3; win-2 still adopted |
| 04.before.host — host state is captured before the reload | **PASS** | {"label":"before-refresh","at":"2026-11-23T20:12:57.473Z","identity":{"username":"rast-u127","uid":200127,"gid":200127,"home":"/var/lib/rast/linux-users/127"},"sessionUnit":"rast-xpra-u127","session":{"active":"active","sub":"running","mainPid":2556687,"memoryBytes":349896704,"tasks":48,"cpuNs":10075344000},"appUnits":[{"unit":"rast-app-u200127-google-chrome-3.service","active":"active","sub":"run |
| 04.before.windows — the adopted window state is captured before the reload | **PASS** | {"count":1,"ids":["win-2"],"wids":["4194307"]} |
| 04.reload — the desktop page reloads | **PASS** | reloaded |
| 04.readopted — the same windows are re-adopted without duplication | **PASS** | 1 window(s), same remote window ids |
| 04.after.host — the same Linux session/processes still run after the reload | **PASS** | unit rast-xpra-u127 active, MainPID 2556687, 16 chrome processes |
| 05.bob.403 — t-bob gets 403 when requesting t-alice's session URL | **PASS** | HTTP 403 |
| 05.anonymous.401 — an anonymous browser gets 401 when requesting the session URL | **PASS** | HTTP 401 |
| 05.bob.session-own — t-bob's own session API never returns t-alice's session | **PASS** | HTTP 200 (own session only) |

## Metrics

| Metric | Value | Unit |
|---|---|---|
| clickToFirstWindowMs | 539 | ms |
| sessionMemoryBytes | 304336896 | bytes |
| sessionTasks | 24 |  |
| appProcessCount | 16 |  |
| appUnitCount | 1 |  |
| adoptedWindowCount | 2 |  |
| refreshReAdoptMs | 2611 | ms |
| sessionMemoryBytesAfterRefresh | 307863552 | bytes |
| processCountAfterRefresh | 16 |  |
| adoptedWindowCountFinal | 1 |  |
| sessionMemoryBytesFinal | 368148480 | bytes |
| sessionTasksFinal | 24 |  |
| processCountFinal | 16 |  |
| appUnitCountFinal | 1 |  |
| appUnitsMemoryBytes | 357765120 | bytes |

## Phases

| Phase | Status | Duration |
|---|---|---|
| 00-preflight — Production reachability, version and native app availability | **PASS** | 5.2 s |
| 01-native-window — Applications -> Google Chrome becomes one adopted native window | **PASS** | 1.4 s |
| 02-appcenter — App Center tile launch; closing App Center keeps the app window | **PASS** | 0.4 s |
| 03-multiwindow — Ctrl+N gives a second independent window; taskbar, drag, resize, minimize, maximize, close | **PASS** | 5.3 s |
| 04-refresh — Page reload re-adopts the same windows without duplicating processes | **PASS** | 2.9 s |
| 05-isolation — Another signed-in user (and anonymous) cannot open t-alice's session URL | **PASS** | 0.8 s |
| 06-metrics — Collect session metrics and write the JSON/markdown report | **PASS** | 0.1 s |

## Screenshots

- `/home/lufria/RAST/tests/e2e/live/screenshots/live-2026-11-23T20-12-44-968/00-desktop-signed-in.png`
- `/home/lufria/RAST/tests/e2e/live/screenshots/live-2026-11-23T20-12-44-968/01-desktop-chrome-window.png`
- `/home/lufria/RAST/tests/e2e/live/screenshots/live-2026-11-23T20-12-44-968/01-window-body-closeup.png`
- `/home/lufria/RAST/tests/e2e/live/screenshots/live-2026-11-23T20-12-44-968/02-appcenter-unavailable.png`
- `/home/lufria/RAST/tests/e2e/live/screenshots/live-2026-11-23T20-12-44-968/03-two-chrome-windows.png`
- `/home/lufria/RAST/tests/e2e/live/screenshots/live-2026-11-23T20-12-44-968/03-after-closing-one-window.png`
- `/home/lufria/RAST/tests/e2e/live/screenshots/live-2026-11-23T20-12-44-968/04-after-refresh.png`
- `/home/lufria/RAST/tests/e2e/live/screenshots/live-2026-11-23T20-12-44-968/05-bob-forbidden.png`
- `/home/lufria/RAST/tests/e2e/live/screenshots/live-2026-11-23T20-12-44-968/05-anonymous-unauthorized.png`

## Notes

- credentials loaded for users: alice, bob
- target: https://desktop.lufria.tech
- browser: 156.0.8078.4 (headless: true)
- production RAST 0.18.3 (RAST)
- t-alice user id 127
- t-bob user id 128
- Google Chrome: id=google-chrome backend=native status=ready
- host state: {"session":{"active":"active","sub":"running","mainPid":2556687,"memoryBytes":304336896,"tasks":24,"cpuNs":7572252000},"appUnits":[{"unit":"rast-app-u200127-google-chrome-3.service","active":"active","sub":"running","memoryBytes":262369280,"tasks":198}],"chromeProcesses":16}
- session viewer URL: /linux-apps/session/<redacted>/
- final: 1 adopted window(s), session unit rast-xpra-u127 active/running, memory 351.1 MiB, 16 Chrome processes
- closed the verification windows on the t-alice desktop

## Failures

- **03.resize** the window resizes and the remote surface follows: window did not resize ({"x":-108,"y":130,"width":1460,"height":764} -> {"x":-108,"y":130,"width":1460,"height":764})
