# RAST live production verification — native Linux apps

- Target: https://desktop.lufria.tech
- Ran at: 2026-11-23T20:20:21.615Z
- Duration: 139.9 s
- Checks: **30 passed, 2 failed, 0 skipped**

## Checks

| Check | Result | Detail |
|---|---|---|
| prod.health — production /healthz answers 200 | **PASS** | HTTP 200 |
| prod.login.alice — t-alice signs in through the real form | **PASS** | {"context":{"_type":"BrowserContext","_guid":"browser-context@79878d704c58c7157aa38af56bc644a3"},"page":{"_type":"Page","_guid":"page@c56d3b2c80a8c14ddcb449ac33569202"},"logs":[{"type":"error","text":"Loading the script 'https://static.cloudflareinsights.com/beacon.min.js/vce701823e78c4301a35b7e07294d87301792088814092' violates the following Content Security Policy directive: \"script-src 'self'\" |
| prod.login.bob — t-bob signs in (for the cross-user isolation check) | **FAIL** | sign-in as t-bob did not reach the desktop (page.waitForSelector: Timeout 120000ms exceeded.); page: RAST Resource Administration & Storage Toolkit A calm, fast home for your self-hosted server. Everything stays on your hardware. Files & shared folders Browse, upload and manage server storage. People & permissions Accounts, quotas, roles and an audit trail. Live operations Monitoring, containers a |
| cleanup.leftover-windows — no leftover native app window from earlier runs | **PASS** | none |
| 01.launch.applications — open Google Chrome from the Applications menu | **PASS** | 1795465205766 |
| 01.window.adopted — exactly one adopted `.linux-native-window` appears | **PASS** | [{"id":"win-2","appId":"linux:google-chrome:4194307","title":"New Tab - Google Chrome","focused":true,"minimized":false,"maximized":false,"rect":{"x":27,"y":40,"width":1440,"height":550},"native":true,"starting":false,"problem":false,"iframeCount":0,"visibleIframes":0,"adopted":[{"wid":"4194307","canvasCount":1,"videoCount":0,"canvases":[{"width":1450,"height":554,"clientWidth":1448,"clientHeight" |
| 01.window.single — exactly one RAST window hosts Chrome (no duplicates) | **PASS** | win-2 |
| 01.window.native-body — the window body is `.linux-native-window` with an adopted remote surface | **PASS** | New Tab - Google Chrome \| wid 4194307 \| canvas 1450x554 |
| 01.window.no-iframe — the app window body contains no iframe (transport stays outside) | **PASS** | 0 iframes |
| 01.window.no-xpra-chrome — no Xpra toolbar/remote-desktop chrome is visible inside the window | **PASS** | no toolbar nodes, Xpra decorations hidden |
| 01.transport.hidden — the single `.linux-native-session-frame` transport iframe is off-screen and outside every window | **PASS** | off-screen at x=-30000 (right=-28280), outside all windows, display:block |
| 01.surface.only-native — no remote viewer surface exists outside the adopted window | **PASS** | all visible canvases/videos are inside the app window |
| 02.reset — no leftover app window before the tile launch | **PASS** | closed 0 window(s) |
| 02.appcenter.open — App Center opens from Applications | **PASS** | win-1 |
| 02.tile.launch — the Google Chrome app tile opens the app | **PASS** | 1795465209489 |
| 02.tile.native-ready — the App Center tile shows Google Chrome as a ready native app | **PASS** | Google Chrome Version 157.0.8103.78-1 NATIVE Open |
| 02.appcenter.no-viewer — App Center does not embed an app viewer/iframe | **PASS** | 0 iframes, 0 embedded native windows |
| 02.window.opened — a native Chrome window appears from the App Center tile | **PASS** | win-3 |
| 02.appcenter.close — closing App Center keeps the Chrome window alive | **PASS** | Chrome window win-3 survived App Center |
| 03.ctrl-n — Ctrl+N inside the Chrome window creates a second independent RAST window | **PASS** | win-2,win-3 (new wid 4194311) |
| 03.taskbar — each window has its own taskbar entry | **PASS** | New Tab - Google Chrome \| New Tab - Google Chrome |
| 03.drag — a window can be dragged by its title bar | **PASS** | {"x":24,"y":60,"width":1448,"height":512} -> {"x":-96,"y":130,"width":1448,"height":512} |
| 03.resize — the window resizes and the remote surface follows | **PASS** | 1448x512 -> 1338x512 (remote 1336x470) |
| 03.minimize-restore — the window minimizes and restores | **PASS** | minimized and restored through the taskbar |
| 03.maximize — the window maximizes to the desktop area | **PASS** | 1480x864 |
| 03.close-one — closing one window leaves the other one running | **PASS** | closed win-3; win-2 still adopted |
| 04.before.host — host state is captured before the reload | **PASS** | {"label":"before-refresh","at":"2026-11-23T20:20:17.774Z","identity":{"username":"rast-u127","uid":200127,"gid":200127,"home":"/var/lib/rast/linux-users/127"},"sessionUnit":"rast-xpra-u127","session":{"active":"active","sub":"running","mainPid":2556687,"memoryBytes":495902720,"tasks":26,"cpuNs":51539088000},"appUnits":[{"unit":"rast-app-u200127-google-chrome-6.service","active":"active","sub":"run |
| 04.before.windows — the adopted window state is captured before the reload | **PASS** | {"count":1,"ids":["win-2"],"wids":["4194307"]} |
| 04.reload — the desktop page reloads | **PASS** | reloaded |
| 04.readopted — the same windows are re-adopted without duplication | **PASS** | 1 window(s), same remote window ids |
| 04.after.host — the same Linux session/processes still run after the reload | **PASS** | unit rast-xpra-u127 active, MainPID 2556687, 14 chrome processes |
| 05.bob.403 — t-bob gets 403 when requesting t-alice's session URL | **FAIL** | Cannot read properties of null (reading 'page') |

## Metrics

| Metric | Value | Unit |
|---|---|---|
| clickToFirstWindowMs | 553 | ms |
| sessionMemoryBytes | 490405888 | bytes |
| sessionTasks | 26 |  |
| appProcessCount | 14 |  |
| appUnitCount | 1 |  |
| appCenterLaunchMs | 1316 | ms |
| adoptedWindowCount | 2 |  |
| refreshReAdoptMs | 2813 | ms |
| sessionMemoryBytesAfterRefresh | 486518784 | bytes |
| processCountAfterRefresh | 14 |  |
| adoptedWindowCountFinal | 1 |  |
| sessionMemoryBytesFinal | 491130880 | bytes |
| sessionTasksFinal | 26 |  |
| processCountFinal | 14 |  |
| appUnitCountFinal | 1 |  |
| appUnitsMemoryBytes | 333533184 | bytes |

## Phases

| Phase | Status | Duration |
|---|---|---|
| 00-preflight — Production reachability, version and native app availability | **ABORTED** | 123.5 s |
| 01-native-window — Applications -> Google Chrome becomes one adopted native window | **PASS** | 1.5 s |
| 02-appcenter — App Center tile launch; closing App Center keeps the app window | **PASS** | 4.9 s |
| 03-multiwindow — Ctrl+N gives a second independent window; taskbar, drag, resize, minimize, maximize, close | **PASS** | 6.0 s |
| 04-refresh — Page reload re-adopts the same windows without duplicating processes | **PASS** | 3.2 s |
| 05-isolation — Another signed-in user (and anonymous) cannot open t-alice's session URL | **ABORTED** | 0.0 s |
| 06-metrics — Collect session metrics and write the JSON/markdown report | **PASS** | 0.2 s |

## Still running on the host when the run finished (left for teardown)

| Unit | State | PID | Memory | Tasks |
|---|---|---|---|---|
| rast-xpra-u126.service | active/running | 2573003 | 278.8 MiB | 7 |
| rast-xpra-u127.service | active/running | 2556687 | 468.9 MiB | 26 |
| rast-app-u200127-google-chrome-6.service | active/running | 2589424 | 318.3 MiB | 194 |

- rast processes: pid 0 ``, pid 0 ``, pid 0 ``, pid 0 ``, pid 0 ``, pid 0 ``, pid 0 ``
- Chrome processes host-wide: 10

## Screenshots

- `/home/lufria/RAST/tests/e2e/live/screenshots/live-2026-11-23T20-18-01-701/login-failure-t-bob.png`
- `/home/lufria/RAST/tests/e2e/live/screenshots/live-2026-11-23T20-18-01-701/01-desktop-chrome-window.png`
- `/home/lufria/RAST/tests/e2e/live/screenshots/live-2026-11-23T20-18-01-701/01-window-body-closeup.png`
- `/home/lufria/RAST/tests/e2e/live/screenshots/live-2026-11-23T20-18-01-701/02-app-center.png`
- `/home/lufria/RAST/tests/e2e/live/screenshots/live-2026-11-23T20-18-01-701/02-chrome-after-appcenter-closed.png`
- `/home/lufria/RAST/tests/e2e/live/screenshots/live-2026-11-23T20-18-01-701/03-two-chrome-windows.png`
- `/home/lufria/RAST/tests/e2e/live/screenshots/live-2026-11-23T20-18-01-701/03-after-closing-one-window.png`
- `/home/lufria/RAST/tests/e2e/live/screenshots/live-2026-11-23T20-18-01-701/04-after-refresh.png`

## Notes

- credentials loaded for users: alice, bob
- target: https://desktop.lufria.tech
- browser: 156.0.8078.4 (headless: true)
- production RAST 0.18.3 (RAST)
- t-alice user id 127
- host state: {"session":{"active":"active","sub":"running","mainPid":2556687,"memoryBytes":490405888,"tasks":26,"cpuNs":48928690000},"appUnits":[{"unit":"rast-app-u200127-google-chrome-6.service","active":"active","sub":"running","memoryBytes":260853760,"tasks":190}],"chromeProcesses":14}
- session viewer URL: /linux-apps/session/<redacted>/
- App Center check using administrator account t-admin
- closed the administrator verification window
- 03.resize note: the first live attempt failed because `.win-resize-se` sat at ~(1354,896), under the ~40px taskbar overlay (desktop 1480x920); the product resize path is fine (dev matrix scenario d asserts RAST + remote Xpra geometry). This run repositions the window and uses the vertically centred west-edge handle (`.win-resize-w`).
- resize: {"x":200,"y":90,"width":1448,"height":512} -> {"x":310,"y":90,"width":1338,"height":512}; remote canvas 1446x470 -> 1336x470
- final: 1 adopted window(s), session unit rast-xpra-u127 active/running, memory 468.4 MiB, 14 Chrome processes
- host left running: 3 active native unit(s) [rast-xpra-u126.service pid=2573003 279MiB, rast-xpra-u127.service pid=2556687 469MiB, rast-app-u200127-google-chrome-6.service pid=2589424 318MiB]; 7 rast process(es); 10 chrome process(es) host-wide
- closed the verification windows on the t-alice desktop

## Failures

- **prod.login.bob** t-bob signs in (for the cross-user isolation check): sign-in as t-bob did not reach the desktop (page.waitForSelector: Timeout 120000ms exceeded.); page: RAST Resource Administration & Storage Toolkit A calm, fast home for your self-hosted server. Everything stays on your hardware. Files & shared folders Browse, upload and manage server storage. People & permissions Accounts, quotas, roles and an audit trail. Live operations Monitoring, containers an
- **00-preflight** Production reachability, version and native app availability: prod.login.bob: sign-in as t-bob did not reach the desktop (page.waitForSelector: Timeout 120000ms exceeded.); page: RAST Resource Administration & Storage Toolkit A calm, fast home for your self-hosted server. Everything stays on your hardware. Files & shared folders Browse, upload and manage server storage. People & permissions Accounts, quotas, roles and an audit trail. Live operations Monitoring, containers an
- **05.bob.403** t-bob gets 403 when requesting t-alice's session URL: Cannot read properties of null (reading 'page')
- **05-isolation** Another signed-in user (and anonymous) cannot open t-alice's session URL: 05.bob.403: Cannot read properties of null (reading 'page')
