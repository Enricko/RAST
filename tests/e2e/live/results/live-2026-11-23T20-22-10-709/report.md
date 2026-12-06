# RAST live production verification — native Linux apps

- Target: https://desktop.lufria.tech
- Ran at: 2026-11-23T20:22:31.260Z
- Duration: 20.6 s
- Checks: **36 passed, 0 failed, 0 skipped**

## Checks

| Check | Result | Detail |
|---|---|---|
| prod.health — production /healthz answers 200 | **PASS** | HTTP 200 |
| prod.login.alice — t-alice signs in through the real form | **PASS** | {"context":{"_type":"BrowserContext","_guid":"browser-context@aa6dc9d88e36b623c838d319cf5cf522"},"page":{"_type":"Page","_guid":"page@6e387df233aee37a88b1cc13329bad76"},"logs":[{"type":"error","text":"Loading the script 'https://static.cloudflareinsights.com/beacon.min.js/vce701823e78c4301a35b7e07294d87301792088814092' violates the following Content Security Policy directive: \"script-src 'self'\" |
| prod.login.bob — t-bob signs in (for the cross-user isolation check) | **PASS** | {"context":{"_type":"BrowserContext","_guid":"browser-context@610398328943a0da25d8231c015f8936"},"page":{"_type":"Page","_guid":"page@adecdbd50d991d46a774d0176d755d20"},"logs":[{"type":"error","text":"Loading the script 'https://static.cloudflareinsights.com/beacon.min.js/vce701823e78c4301a35b7e07294d87301792088814092' violates the following Content Security Policy directive: \"script-src 'self'\" |
| prod.native.enabled — the server offers the native Linux app API | **PASS** | {"appId":"google-chrome","backend":"native","status":"ready"} |
| prod.native.session-api — GET /api/linux-apps/session answers for t-alice | **PASS** | {"hasSession":true} |
| cleanup.leftover-windows — no leftover native app window from earlier runs | **PASS** | none |
| 01.launch.applications — open Google Chrome from the Applications menu | **PASS** | 1795465334746 |
| 01.window.adopted — exactly one adopted `.linux-native-window` appears | **PASS** | [{"id":"win-2","appId":"linux:google-chrome:4194307","title":"New Tab - Google Chrome","focused":true,"minimized":false,"maximized":false,"rect":{"x":36,"y":44,"width":1427,"height":464},"native":true,"starting":false,"problem":false,"iframeCount":0,"visibleIframes":0,"adopted":[{"wid":"4194307","canvasCount":1,"videoCount":0,"canvases":[{"width":1446,"height":470,"clientWidth":1444,"clientHeight" |
| 01.window.single — exactly one RAST window hosts Chrome (no duplicates) | **PASS** | win-2 |
| 01.window.native-body — the window body is `.linux-native-window` with an adopted remote surface | **PASS** | New Tab - Google Chrome \| wid 4194307 \| canvas 1446x470 |
| 01.window.no-iframe — the app window body contains no iframe (transport stays outside) | **PASS** | 0 iframes |
| 01.window.no-xpra-chrome — no Xpra toolbar/remote-desktop chrome is visible inside the window | **PASS** | no toolbar nodes, Xpra decorations hidden |
| 01.transport.hidden — the single `.linux-native-session-frame` transport iframe is off-screen and outside every window | **PASS** | off-screen at x=-30000 (right=-28280), outside all windows, display:block |
| 01.surface.only-native — no remote viewer surface exists outside the adopted window | **PASS** | all visible canvases/videos are inside the app window |
| 02.reset — no leftover app window before the tile launch | **PASS** | closed 0 window(s) |
| 02.appcenter.open — App Center opens from Applications | **PASS** | win-1 |
| 02.tile.launch — the Google Chrome app tile opens the app | **PASS** | 1795465338367 |
| 02.tile.native-ready — the App Center tile shows Google Chrome as a ready native app | **PASS** | Google Chrome Version 157.0.8103.78-1 NATIVE Open |
| 02.appcenter.no-viewer — App Center does not embed an app viewer/iframe | **PASS** | 0 iframes, 0 embedded native windows |
| 02.window.opened — a native Chrome window appears from the App Center tile | **PASS** | win-3 |
| 02.appcenter.close — closing App Center keeps the Chrome window alive | **PASS** | Chrome window win-3 survived App Center |
| 03.ctrl-n — Ctrl+N inside the Chrome window creates a second independent RAST window | **PASS** | win-2,win-3 (new wid 4194311) |
| 03.taskbar — each window has its own taskbar entry | **PASS** | New Tab - Google Chrome \| New Tab - Google Chrome |
| 03.drag — a window can be dragged by its title bar | **PASS** | {"x":28,"y":60,"width":1444,"height":428} -> {"x":-92,"y":130,"width":1444,"height":428} |
| 03.resize — the window resizes and the remote surface follows | **PASS** | 1444x428 -> 1334x428 (remote 1332x386) |
| 03.minimize-restore — the window minimizes and restores | **PASS** | minimized and restored through the taskbar |
| 03.maximize — the window maximizes to the desktop area | **PASS** | 1480x864 |
| 03.close-one — closing one window leaves the other one running | **PASS** | closed win-3; win-2 still adopted |
| 04.before.host — host state is captured before the reload | **PASS** | {"label":"before-refresh","at":"2026-11-23T20:22:26.792Z","identity":{"username":"rast-u127","uid":200127,"gid":200127,"home":"/var/lib/rast/linux-users/127"},"sessionUnit":"rast-xpra-u127","session":{"active":"active","sub":"running","mainPid":2556687,"memoryBytes":547254272,"tasks":26,"cpuNs":56019381000},"appUnits":[{"unit":"rast-app-u200127-google-chrome-7.service","active":"active","sub":"run |
| 04.before.windows — the adopted window state is captured before the reload | **PASS** | {"count":1,"ids":["win-2"],"wids":["4194307"]} |
| 04.reload — the desktop page reloads | **PASS** | reloaded |
| 04.readopted — the same windows are re-adopted without duplication | **PASS** | 1 window(s), same remote window ids |
| 04.after.host — the same Linux session/processes still run after the reload | **PASS** | unit rast-xpra-u127 active, MainPID 2556687, 14 chrome processes |
| 05.bob.403 — t-bob gets 403 when requesting t-alice's session URL | **PASS** | HTTP 403 |
| 05.anonymous.401 — an anonymous browser gets 401 when requesting the session URL | **PASS** | HTTP 401 |
| 05.bob.session-own — t-bob's own session API never returns t-alice's session | **PASS** | HTTP 200 (own session only) |

## Metrics

| Metric | Value | Unit |
|---|---|---|
| clickToFirstWindowMs | 544 | ms |
| sessionMemoryBytes | 504860672 | bytes |
| sessionTasks | 26 |  |
| appProcessCount | 14 |  |
| appUnitCount | 1 |  |
| appCenterLaunchMs | 1342 | ms |
| adoptedWindowCount | 2 |  |
| refreshReAdoptMs | 2566 | ms |
| sessionMemoryBytesAfterRefresh | 516894720 | bytes |
| processCountAfterRefresh | 14 |  |
| adoptedWindowCountFinal | 1 |  |
| sessionMemoryBytesFinal | 541184000 | bytes |
| sessionTasksFinal | 26 |  |
| processCountFinal | 14 |  |
| appUnitCountFinal | 1 |  |
| appUnitsMemoryBytes | 333152256 | bytes |

## Phases

| Phase | Status | Duration |
|---|---|---|
| 00-preflight — Production reachability, version and native app availability | **PASS** | 3.5 s |
| 01-native-window — Applications -> Google Chrome becomes one adopted native window | **PASS** | 1.5 s |
| 02-appcenter — App Center tile launch; closing App Center keeps the app window | **PASS** | 4.8 s |
| 03-multiwindow — Ctrl+N gives a second independent window; taskbar, drag, resize, minimize, maximize, close | **PASS** | 6.1 s |
| 04-refresh — Page reload re-adopts the same windows without duplicating processes | **PASS** | 3.0 s |
| 05-isolation — Another signed-in user (and anonymous) cannot open t-alice's session URL | **PASS** | 0.8 s |
| 06-metrics — Collect session metrics and write the JSON/markdown report | **PASS** | 0.1 s |

## Still running on the host when the run finished (left for teardown)

| Unit | State | PID | Memory | Tasks |
|---|---|---|---|---|
| rast-xpra-u126.service | active/running | 2573003 | 299.2 MiB | 7 |
| rast-xpra-u127.service | active/running | 2556687 | 514.7 MiB | 26 |
| rast-app-u200127-google-chrome-7.service | active/running | 2596141 | 149.9 MiB | 125 |

- rast processes: pid 2468550 `sudo bash -c echo $$ >"$1"; shift; exec "$@" bash /tmp/rast-e2e/pids/worker.pid env RAST_WORKER_SOCKET_GROUP=rast RAST_WORKER_ALLOWED_UID=993 /usr/local/bin/rast --config /tmp/rast-e2e/rast.toml worker`, pid 2468553 `/usr/local/bin/rast --config /tmp/rast-e2e/rast.toml worker`, pid 2468620 `sudo bash -c echo $$ >"$1"; shift; exec "$@" bash /tmp/rast-e2e/pids/helper.pid /usr/local/bin/rast --config /tmp/rast-e2e/rast.toml native-helper`, pid 2468623 `/usr/local/bin/rast --config /tmp/rast-e2e/rast.toml native-helper`, pid 2532752 `sudo -u rast bash -c echo $$ >"$1"; shift; exec "$@" bash /tmp/rast-e2e/pids/server.pid /tmp/rast-e2e/bin/rast --config /tmp/rast-e2e/rast.toml serve`, pid 2532755 `/tmp/rast-e2e/bin/rast --config /tmp/rast-e2e/rast.toml serve`, pid 2597802 `sudo -n pgrep -af rast --config`
- Chrome processes host-wide: 10

## Screenshots

- `/home/lufria/RAST/tests/e2e/live/screenshots/live-2026-11-23T20-22-10-709/00-desktop-signed-in.png`
- `/home/lufria/RAST/tests/e2e/live/screenshots/live-2026-11-23T20-22-10-709/01-desktop-chrome-window.png`
- `/home/lufria/RAST/tests/e2e/live/screenshots/live-2026-11-23T20-22-10-709/01-window-body-closeup.png`
- `/home/lufria/RAST/tests/e2e/live/screenshots/live-2026-11-23T20-22-10-709/02-app-center.png`
- `/home/lufria/RAST/tests/e2e/live/screenshots/live-2026-11-23T20-22-10-709/02-chrome-after-appcenter-closed.png`
- `/home/lufria/RAST/tests/e2e/live/screenshots/live-2026-11-23T20-22-10-709/03-two-chrome-windows.png`
- `/home/lufria/RAST/tests/e2e/live/screenshots/live-2026-11-23T20-22-10-709/03-after-closing-one-window.png`
- `/home/lufria/RAST/tests/e2e/live/screenshots/live-2026-11-23T20-22-10-709/04-after-refresh.png`
- `/home/lufria/RAST/tests/e2e/live/screenshots/live-2026-11-23T20-22-10-709/05-bob-forbidden.png`
- `/home/lufria/RAST/tests/e2e/live/screenshots/live-2026-11-23T20-22-10-709/05-anonymous-unauthorized.png`

## Notes

- credentials loaded for users: alice, bob
- target: https://desktop.lufria.tech
- browser: 156.0.8078.4 (headless: true)
- production RAST 0.18.3 (RAST)
- t-alice user id 127
- t-bob user id 128
- Google Chrome: id=google-chrome backend=native status=ready
- host state: {"session":{"active":"active","sub":"running","mainPid":2556687,"memoryBytes":504860672,"tasks":26,"cpuNs":52897603000},"appUnits":[{"unit":"rast-app-u200127-google-chrome-7.service","active":"active","sub":"running","memoryBytes":250318848,"tasks":182}],"chromeProcesses":14}
- session viewer URL: /linux-apps/session/<redacted>/
- App Center check using administrator account t-admin
- closed the administrator verification window
- 03.resize note: the first live attempt failed because `.win-resize-se` sat at ~(1354,896), under the ~40px taskbar overlay (desktop 1480x920); the product resize path is fine (dev matrix scenario d asserts RAST + remote Xpra geometry). This run repositions the window and uses the vertically centred west-edge handle (`.win-resize-w`).
- resize: {"x":200,"y":90,"width":1444,"height":428} -> {"x":310,"y":90,"width":1334,"height":428}; remote canvas 1442x386 -> 1332x386
- final: 1 adopted window(s), session unit rast-xpra-u127 active/running, memory 516.1 MiB, 14 Chrome processes
- closed the verification windows on the t-alice desktop
- host left running: 3 active native unit(s) [rast-xpra-u126.service pid=2573003 299MiB, rast-xpra-u127.service pid=2556687 515MiB, rast-app-u200127-google-chrome-7.service pid=2596141 150MiB]; 7 rast process(es); 10 chrome process(es) host-wide

No failures.
