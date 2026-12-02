# Security audit remediation: RAST run-1

- **Audit and triage:** `~/security-audit-skill/RAST/run-1/` (`findings.json`, `TRIAGE.md`; `#` below is the record index used there)
- **Branch:** `security/audit-fixes` in the worktree `/home/lufria/RAST-security-fixes`, based on `ef26a25` (main)
- **Scope of this pass:** code and tests in the worktree, plus the read-only server checks the owner approved on 2026-12-02 (results under [Server checks](#server-checks-2026-12-02)). Nothing was pushed, deployed, restarted, rotated or reconfigured; the developer instance and the network were left as they were.
- **Second round (2026-12-02):** the owner decided B1, B2 and B3 (built, with the owner's conditions), asked for the deferred #30 and #38 (built), and did not accept the triage's rejection of #4: window sessions get the scoped design under [B4](#b4-scoped-window-sessions-plan), and the deploy waits for it.

## How each fix was checked

Every `fix(security)` commit carries its audit fingerprint in an `Audit:` line and adds a regression test. Each test was run against the code before the fix (fix reverted, test kept) and failed there, then passed with the fix. Where a fix has two layers, a mutation run (one layer put back) confirmed the test pins each layer.

Gates at the head of the branch (re-run 2026-12-02 after the second round):

| Gate | Result |
| --- | --- |
| `cargo fmt --all -- --check` | clean |
| `cargo clippy --all-targets -- -D warnings` | clean |
| `cargo test --lib` | 615 passed, 4 ignored |
| `cargo test --test api_e2e` / `event_kinds` / `packages_e2e` | 66 / 2 / 9 passed |
| `frontend`: `tsc --noEmit` | clean |
| `frontend`: `npm test` | 154 / 154 passed |
| `frontend`: `RAST_BROWSER_TESTS=1 npm run test:browser` (headless Chrome) | 20 / 20 passed |
| `frontend`: `vite build` | built |

`5daf381 style(apphost)` is a separate `cargo fmt` of `src/apphost/migrate.rs`, drift that was already present at `ef26a25`.

Status legend:
- **fixed:** a code change and a regression test are on the branch.
- **rejected:** current source refutes the finding, or it is already controlled. The evidence is given.
- **needs-deployment:** the source half is settled, and exposure depends on facts about the running server. The exact owner check is given.
- **blocked:** the fix needs a decision from the owner (an API change or a design trade-off).
- **deferred:** a valid low finding in a file this pass did not otherwise change (the pass rule: lows only where they share a file with a higher-priority fix).

## Findings

### High

| # | Fingerprint | Status | Commit(s) | Tests | Residual risk |
| --- | --- | --- | --- | --- | --- |
| 5 | `frontend/src/apps/mail/compose.ts:editor-innerHTML:draft-html-from-shared-address` | fixed | `215a11c` drafts scoped to their author; `f401b6e` inert-HTML allowlist on save (server, `src/mail/safe_html.rs`) and before the editor shows a draft (`sanitize.ts`, DOMParser, no `innerHTML` of stored HTML); `ab126d1` attachments served as `application/octet-stream` | `api_e2e::shared_mailbox_drafts_stay_with_their_author`, `api_e2e::mail_drafts_keep_only_inert_html`, `mail::safe_html::tests::{editor_formatting_stays,active_content_is_refused}`, `frontend/tests/browser/mail-sanitize.browser.ts`, `api_e2e::mail_attachments_are_sent_as_plain_bytes` | The two allowlists (`sanitize.ts`, `safe_html.rs`) must stay in step; each file names the other. Drafts stored before the fix keep their bytes until next saved, and are cleaned whenever the editor opens them. |
| 10 | `packages/sandbox.rs:run-output-reopen-follows-check-symlink` | fixed | `3c06224`: check output is created `O_NOFOLLOW`/`create_new`, unlinked, and read back through RAST's own descriptors | `packages::sandbox::tests::a_check_cannot_swap_its_output_for_a_link`, `…::a_check_cannot_hold_the_job_with_a_fifo` | Third-party checks still run with every Landlock right inside their scratch home, by design. |
| 27 | `src/mail/smtpd.rs:serve:data-buffer-aggregate-exhaustion` | fixed | `e681e81`: at most 4 messages in DATA at once (process-wide), 10-minute DATA deadline, others get `452 4.3.1` before sending; `a47a15d`: a 512 MiB disk reserve, so mail is refused (`452`) or not stored when the disk is short of room | `api_e2e::smtp_messages_arriving_at_once_are_bounded`, `api_e2e::mail_is_not_stored_when_the_disk_is_short_of_room` | Peak inbound heap ≈ 4 × 25 MiB plus parsing. Recipient fan-out stays at the existing `MAX_RCPT = 100`, deduplicated per address. A per-account mail quota is not part of this pass; the disk reserve protects the host as a whole. |
| 28 | `src/packages/shell.rs:root-login-shell-path:unfiltered-packages-bin` | fixed | `7a7d75d`: imported (`github`) package shims live in `packages/imported-bin`. The profile script appends that directory after the system's for non-root users, and root never gets it. Official shims stay in `packages/bin`; the `/usr/local/bin` allowlist is unchanged. `start()` moves existing imported shims over. | `packages::install::tests::imported_commands_never_shadow_the_system_or_reach_root` | Non-root users still run imported commands by name when no system command has that name, which is the intended use. **Deployment:** see owner actions 1 and 2. |
| 35 | `studio-runner-spawn-inherits-service-uid-data-dir-secrets` | fixed (admin-only) | `284dd8c`: `access::app_admin_only("studio")`. A direct or group `allow` rule no longer grants Studio to a non-admin, and Studio left the grantable apps. | `api_e2e::studio_is_for_administrators_whatever_a_rule_says` | An administrator's Studio code still runs as uid `rast` and can read `secret.key` and `rast.db`. Administrators already hold root through the Terminal, so per-project uid, namespace or Landlock confinement is future work. |
| 4 | `apphost/window-session-unbound-user` | **open**: partly hardened; scoped design planned (B4); **deploy held** | `9260810`: the account must be one that may open the calling app (`proxy::may_open`), and the cookie signs in only requests from this server; `dc1ca2c` (#3): it ends 12 h after it starts | `api_e2e::window_sessions_follow_the_app_grant_and_stay_on_the_server`, `auth::session::tests::window_sessions_never_outlive_their_hours` | It is still a **full session** of the account: the window can call every API the account can (an administrator's reaches `/api/users`, `/api/security`, `/api/terminal`), and nothing from the account itself agrees to the app acting as it. The triage rated the root cause a trust-boundary false positive (an official app server runs as uid `rast` and can write session rows directly); the owner keeps the audit's high rating. Plan: [B4](#b4-scoped-window-sessions-plan). |

### Medium

| # | Fingerprint | Status | Commit | Tests | Residual risk |
| --- | --- | --- | --- | --- | --- |
| 7 | `mail.fetch.recipient-headers-sender-controlled-routing` | fixed | `13a3eaf`: a fetch account without a fixed address delivers to the first address of the **topmost** `Delivered-To`/`X-Original-To`/… header only; without one, the message stays on the provider | `mail::fetch::tests::fetched_mail_goes_where_the_provider_delivered_it` | Behaviour change, documented in `docs/MAIL.md`: a provider that adds no envelope header leaves such mail on the provider (owner action 4). |
| 9 | `mail.thread.read.single-address-check` | fixed | `b2e2ab1`: `store::thread`/`threads` filter rows to the viewer's held addresses before marking seen and before serialising | `api_e2e::conversations_show_only_held_addresses` | None beyond the address-holding model. |
| 12 | `src/api/auth.rs:change-password:unthrottled-current-password-check` | fixed | `04e830e`: password change, recovery-code regeneration and 2FA-off count each current-password check against the account's sign-in limiter (10 per 15 min, then 429); Argon2 verify moved to a blocking thread | `api_e2e::password_change_guesses_are_limited` | The limiter is in memory (a restart clears it) and is shared with sign-in for that username, so ten bad tries from a session also hold off sign-in for 15 minutes. |
| 16 | `src/api/auth.rs:two_factor_regenerate:password-only` | fixed (owner decision B1) | `57fd15e`: `POST /api/auth/2fa/recovery-codes` also takes `code`, a current 6-digit code or an unused recovery code (used up). Without one or with a wrong one: 403 and the codes stay. The old set is deleted in the same transaction, so old codes stop at once. Control Panel → Profile asks for the code. | `api::auth::tests::new_recovery_codes_need_the_second_factor` (no code → 403; TOTP → 200; recovery code → 200; old code → 403 there and 401 at sign-in) | **Breaking:** `code` is a new required field. A wrong *password* still answers 401 as before (the desktop treats any 401 as a lost session; see the note under B2). |
| 17 | `src/api/auth.rs:two_factor_setup:session-only-enrollment` | fixed (owner decision B2) | `ee1c921`: `POST /api/auth/2fa/confirm` also takes the current `password`, checked through the rate-limited path of #12. Missing or wrong: 403, 2FA stays off. Both enrolment dialogs (Control Panel and the policy-required one) ask for it. | `api::auth::tests::enrolling_2fa_needs_the_current_password` (no password → 403, wrong → 403, right → 200 and enabled); the existing 2FA flow tests now send the password | **Breaking:** `password` is a new required field. 403 rather than 401 for a wrong password, because the desktop signs out on any 401. `setup` still starts an enrolment with the session alone; it changes nothing until `confirm`. |
| 18 | `src/api/events.rs:session-revoked-stream-not-closed` | fixed | `66bf3be`: the stream ends right after its `session.revoked` frame (session gone, account deactivated, or role changed) | `api_e2e::the_event_stream_ends_with_its_session` | Up to `SESSION_CHECK_INTERVAL` (20 s) between the change and the stream's end. |
| 20 | `src/api/studio.rs:handle_deployed:owner-deactivation-not-revoked` | fixed | `5c2dc31`: `studio::owner_may_run` (active administrator) gates `/app/{slug}`. `load_owner` refuses other owners for run, deploy, package and static serving. Demoting or deactivating an account stops and undeploys its projects. | `api_e2e::studio_apps_end_with_their_owners_rights` (mutation-checked: each layer is needed) | Projects of a non-admin owner stay in the database, shown as "Owner Not Administrator", with their files untouched. |
| 22 | `src/apphost/host_api.rs:files-bytes-resolved-path-reopen` | fixed | `e916d19`: `files_bytes` reads like File Station's preview: lstat, `O_NOFOLLOW` open, same-inode check, capped read from that descriptor | `api_e2e::host_api_bytes_never_follow_a_swapped_link` (before the fix: 3 of 3000 reads returned the outside file) | A swapped **parent** directory is outside `safe_path`'s last-component guard. That gap is shared with File Station's own readers. |
| 25 | `src/mail/hooks.rs:parse:unbounded-recipient-extraction` | fixed | `0fce83b`: HashSet de-duplication, at most `MAX_RECIPIENTS` (50) per header kind and per posted list | `mail::fetch::tests::recipients_in_headers_are_bounded`, `mail::hooks::tests::posted_recipients_are_bounded` | None noted. |
| 26 | `src/mail/smtpd.rs:check:dmarc-timeout-fail-open` | fixed | `8356868`: more than 8 `DKIM-Signature` fields gets `550 5.7.1` before any lookup; checks that run past 30 s defer the message (`451 4.7.0`) and nothing is stored | `api_e2e::smtp_checks_that_cannot_finish_never_let_mail_in_unchecked`, `mail::smtpd::tests::dkim_signatures_are_counted_in_the_header_section_only` | Senders behind very slow DNS are deferred, and their MTAs retry. |
| 34 | `storage/shares/create-reuses-live-container` | fixed | `ecde4f9`: a new share (or group workspace) whose folder a live share already uses gets `<name>~<8 hex>` | `api_e2e::a_new_share_never_takes_a_live_shares_folder` | Shares aliased **before** the fix stay aliased (owner check C1). |

### Low

| # | Fingerprint | Status | Commit | Tests | Residual risk |
| --- | --- | --- | --- | --- | --- |
| 3 | `apphost/window-session-ttl-not-capped` | fixed | `dc1ca2c`: a window session ends 12 h after it starts, whatever the sliding expiry | `auth::session::tests::window_sessions_never_outlive_their_hours` | None noted. |
| 13 | `src/api/auth.rs:login:account-wide-lockout` | fixed (owner decision B3) | `5ba27c9`: lockout per name and address (`src/auth/lockout.rs`, migration `0032_login_lockouts`). Only wrong passwords count; a right one from an address that is not locked signs in. Names without an account lock the same way, and a disabled account checks the password first, so answers are the same for every name. The per-account limit (10 tries in 15 minutes, all addresses) is unchanged. A new password ends the account's lockouts. | `api_e2e::failed_sign_ins_lock_only_their_own_address` (5 failures from one address leave the owner free elsewhere; 10 spread failures → 429; same answers for unknown and disabled names), `auth::lockout::tests::*` | Guessing spread over many addresses is held by the per-account limiter, which is in memory (a restart clears it). Schema 31 → 32: back up `rast.db` before deploying. `users.failed_attempts`/`locked_until` stay in the table, unread. |
| 14 | `src/api/auth.rs:login:success-resets-ip-limiter` | fixed | `8d03d7a`: a successful sign-in takes back only its own attempt (`RateLimiter::forget_one`); earlier failures still count | `api_e2e::signing_in_never_forgives_an_addresss_failures` | None noted. |
| 29 | `src/security/autoblock.rs:signed_in-address-failure-budget-reset` | fixed | `8d03d7a`: Auto Block keeps an address's failures after a sign-in (`autoblock::signed_in` removed) | same test (mutation-checked) | None noted. |
| 19 | `src/api/mail.rs:thread:state-changing-get-bypasses-csrf` | fixed | `e04129f`: the read mark is set only for `Sec-Fetch-Site: same-origin`/`none`, or when the header is absent (API clients) | `api_e2e::only_rast_itself_marks_a_conversation_read` | Old browsers that never send `Sec-Fetch-Site` behave as before. |
| 30 | `src/studio/serve.rs:proxy_to_loopback:set-cookie-passthrough` | fixed | `c34d764`: a running project's answer loses `Set-Cookie`, `Set-Cookie2`, `Clear-Site-Data` and `Service-Worker-Allowed` | `studio::serve::tests::a_project_server_never_sets_rasts_cookies` | `/app/{slug}` is still served on RAST's origin, so an administrator's app page runs same-origin script (the audit's complete fix is an opaque origin for Studio apps; future work). |
| 38 | `studio/serve.rs:public_dir_symlink_escape` | fixed | `14a73ec`: the canonical project folder is the anchor (a public folder that resolves outside it → 404), and the `index.html` fallback for app routes is held to the public folder too | `api_e2e::a_studio_public_folder_stays_inside_its_project` (mutation-checked: each check is needed) | Check and read are separate path operations (canonicalise, then read), so a link swapped in between by someone who can write the project folder is outside this check; that is an administrator's own folder. |
| 21 | `src/apphost/host_api.rs:event-and-audit-prefix-shadowing` | rejected | none | none | Triage evidence: the actor is an official app server with RAST's own rights; it can revoke sessions and write audit rows in `rast.db` directly (`host_api.rs:422-444`). |

### Needs-validation leads

Paths below assume the defaults (`/var/lib/rast`, `/etc/rast`); every command only reads. `sqlite3` runs as `rast` (`sudo -u rast sqlite3 /var/lib/rast/rast.db "<query>"`).

| # | Fingerprint | Status | Evidence or exact owner check |
| --- | --- | --- | --- |
| 6 | `mail.auth-results.bottom-most-header-wins` | **fixed** (`b78ae41`, test `mail::store::tests::the_newest_authentication_results_decides`) | The source defect is verified: `mail-parser 0.11.9` `header_raw` is `iter().rev().find`, so both readers took the bottom-most header. The fix reads the topmost header and holds whatever the provider does. Optional check: send yourself a message carrying a hand-written `Authentication-Results: mx.cloudflare.net; dmarc=pass` and see whether the provider's copy keeps it. |
| 8 | `mail.outbox.direct.mx-private-target` | needs-deployment | `SELECT value FROM settings WHERE key = 'mail.send_mode';` A value of `direct` means exposed: outbound delivery then connects to whatever MX a recipient domain names, private addresses included. `relay`, `off` or no row means not exposed. |
| 15 | `src/api/auth.rs:login:unbounded-concurrent-argon2` | needs-deployment (2026-12-02: `MemoryMax=1073741824`, `MemoryHigh=536870912`, so the service is capped at 1 GiB; the proxy concurrency and `trusted_proxies` parts are still to check) | `systemctl show rast -p MemoryMax -p MemoryHigh -p MemorySwapMax`; `systemctl cat rast` (drop-ins); `free -h`; `ps -o rss= -C rast`; `grep -n trusted_proxies /etc/rast/rast.toml`; the reverse proxy's or tunnel's concurrency limit. Exposure grows with the number of client addresses an attacker can present (wide `trusted_proxies`) and shrinks with a low `MemoryMax` plus a proxy concurrency cap. |
| 23 | `src/apphost/proxy.rs:may_open:read-only-grant-ignored` | needs-deployment | `SELECT id, type, source FROM packages WHERE id IN ('applications','backup');` No rows means not exposed. If a row exists, check whether that app's manifest declares a server and how the app gates writes for read-only accounts. |
| 24 | `src/auth/mod.rs:client_ip:cf-connecting-ip-precedence` | needs-deployment | `systemctl is-active cloudflared`; `grep -n -A3 trusted_proxies /etc/rast/rast.toml`; `ss -ltnp 'sport = :8720'`; `grep -rni cf-connecting-ip /etc/nginx /etc/caddy 2>/dev/null`. Exposed when a trusted proxy forwards a client-supplied `CF-Connecting-IP`, or when port 8720 is reachable from a trusted-proxy range by anyone other than the proxy. |
| 31 | `src/studio/serve.rs:serve_static_from_dir:private-static-public-cache` | needs-deployment | Cloudflare dashboard → Caching → Cache Rules: any rule caching `/app/*` regardless of cookies. Signed out, run `curl -sI https://<rast host>/app/<private-slug>/<file>.js` twice and look for `cf-cache-status: HIT` on the second call. |
| 33 | `src/update.rs:run:unauthenticated-release-artifact` | needs-deployment | The updater trusts `SHA256SUMS` from the same GitHub release (`src/update.rs:87-151`), so the boundary is the repository. Check: `gh api repos/Enricko/rast/rulesets` (a tag ruleset covering `v*` that restricts create, update and delete); `gh api repos/Enricko/rast/collaborators --jq '.[]\|[.login,.role_name]'` (who can push tags or edit releases); Settings → General → Releases → release immutability; 2FA on every account with write access. Signed releases or attestations would make this hold without those settings. |
| 37 | `studio-runner:start:root-helper-peer-uid-confused-deputy` | needs-deployment; **checked 2026-12-02: no past non-admin exposure** (see [Server checks](#server-checks-2026-12-02)); non-admin path closed by `284dd8c` | `systemctl is-enabled rast-terminal.service`; `systemctl cat rast-terminal.service` (`User=` or peer drop-ins). Past exposure (decides rotation R1): `SELECT u.username FROM user_app_rules r JOIN users u ON u.id = r.user_id WHERE r.app_id = 'studio' AND r.rule = 'allow' AND u.role != 'admin';`, `SELECT g.name FROM group_app_rules r JOIN groups g ON g.id = r.group_id WHERE r.app_id = 'studio' AND r.rule = 'allow';`, `SELECT p.name, u.username FROM sandbox_projects p JOIN users u ON u.id = p.owner_id WHERE u.role != 'admin';`. |
| 39 | `web-window/postMessage/frame-document-identity` | needs-deployment | In the official web-app release bundles (rast-packages builds), look for code that navigates its own frame to a third-party HTTPS origin (`location.href`/`assign`/`replace`, `window.open(..., "_self")`). None means not exposed; any such app lets that origin's page talk to the bridge (`web-bridge.ts:218` posts with `"*"`). |
| 2 | `apphost/terminal-run-non-admin-root` | rejected (already controlled) | The caller is an official app server running as uid `rast`, and the helper accepts uid `rast` peers on its `0660 root:rast` socket (`src/terminal/helper.rs:1236-1238,1282-1285`), so the host API is not the boundary. Residual: RAST AI's own role check (outside this repo). |
| 32 | `src/terminal/helper.rs:serve:caller-asserted-session-owner` | rejected (already controlled) | Only uid `rast` or root can connect. The one lower-trust route to that uid was Studio, which is now admin-only (`284dd8c`). |
| 36 | `studio-runner:start:inherited-service-environment` | rejected (subsumed by #35) | The same-uid child could already read `/proc/<rast pid>/environ`, `secret.key` and `rast.db`. `env_clear` in `src/studio/runner.rs` remains worthwhile hygiene. |

## Owner decisions

- **B1 (#16):** go, built in `57fd15e`.
- **B2 (#17):** go, built in `ee1c921`.
- **B3 (#13):** go with conditions (failures only; the per-account 10/15 min limit stays; uniform answers that reveal no names), built in `5ba27c9`.
- **#30, #38:** go, built in `c34d764` and `14a73ec`.
- **B4 (#4):** "leave as is" was not accepted. The owner asked for a scoped window session (bound to app + account + grant, reaching only that window's endpoints, 12 h absolute, never a full browser session; one-time consent instead of 2FA per window is fine; a full session only with 2FA or explicit approval). The plan is below; nothing of it is built yet, and the deploy waits for it (or for the owner's explicit risk acceptance).

A note for B1/B2: the desktop's API client treats every 401 as a lost session and shows the sign-in page (`frontend/src/core/api.ts:167`). The new step-up checks answer 403 for that reason. The older "current password is incorrect" answers of password change, recovery codes and 2FA-off are still 401, so a typo there signs the desktop out; changing them to 403 is a small follow-up.

## B4: scoped window sessions (plan)

**Today, on this branch.** RAST AI asks `POST /v1/users/{id}/window-sessions` (host API 3) for a session of the account, then opens `localUrl/?window=<appId>` in a headless Chrome on the server, for RAST's own (desktop) apps only; web page apps use `/api/appweb` and take no session. `9260810` requires that the account may open the calling app and accepts the cookie only from this server; `dc1ca2c` ends the session 12 h after it starts (it is minted with a 12 h expiry and never extended past that). What remains open: the session is the account's full session, it is not tied to the window's app, and the account never agreed.

**Design.**
1. **Bound at mint (host API 8).** The request names the window: `{"app": "<appId>"}`. RAST mints only when (a) `<appId>` is a desktop app the account may open now (`access::app_access`; admin-only apps for administrators only); (b) the account may open the calling app (as today); (c) the account has consented (point 4). The session row records `window_app` and `window_minted_by` (migration). No `app` → 400.
2. **Scoped on every request** (`require_auth`). A window session reaches only:
   - routes whose `access::middleware::app_for_path` is its app, plus that app's extra areas from the frontend inventory (Monitor: `/api/system`; Control Panel would add `/api/access`, `/api/network`, `/api/security`, `/api/system`, but see point 5);
   - the window frame's own reads: `GET /api/auth/me`, `GET /api/bootstrap`, `/api/appearance`, `/api/desktop` window state, `/api/notifications`, and `GET /api/events` filtered to its app's event kinds and the session kinds.

   Everything else answers 403 "this window's session reaches only <App>". Always refused, whatever the app: every other `/api/auth/*` route (password, 2FA, sessions, sign-out-all), `/api/terminal`, `/api/update`, `/api/packages`.
3. **Lifetime.** 12 h from creation, never touched or extended (validate skips the sliding update for these rows). The session also ends when consent is withdrawn, the app grant goes, the role changes, the account is disabled, or the calling app is uninstalled; the event stream closes with it (`66bf3be`).
4. **Consent instead of 2FA per window.** Once per calling app and target app, the account allows it from its own signed-in browser session: Control Panel → Profile → "Apps that open windows as you", or a desktop prompt the first time RAST AI asks. Giving consent asks for the password, and the 2FA code when 2FA is on (the same step-up as B1/B2). Withdrawing it ends those windows at once. Table: `window_consents(user_id, minted_by, app_id, created_at)`.
5. **No full sessions from the host API.** Sensitive desktop apps (Control Panel, Terminal, Sandbox Studio, Backup, App Center, Applications/Docker) get no window sessions in this design. If one is wanted later: approval per window, from the account's own session, with the 2FA code.
6. **Visibility.** The Sessions list shows "RAST AI window: File Station, until 18:00" and can end it; the audit entry `auth.window_session` names the calling app, the window app and the consent.

**Rollout without breaking RAST AI.**
1. RAST AI release (rast-packages `ai-agent`): send `{"app": app.id}` when opening a desktop window, and on 403 "consent needed" tell the person where to allow it. An older RAST ignores the body.
2. RAST release (this branch plus B4): host API 8 with mint rules, scoping, lifetime and the consent UI. Until a person consents, RAST AI opens no RAST-app windows for them; web page app windows are unaffected.

**Tests to add.**
- Mint: without consent → 403; with consent → 200 and scoped; a sensitive app → 403; no `app` → 400.
- A File Station window session: `GET /api/files` → 200; `GET /api/users`, `GET /api/mail/…`, `POST /api/auth/password`, `GET /api/terminal/…` → 403.
- After 12 h → 401 and no extension on use; consent withdrawn or grant removed → 401 or 403, and the event stream ends; from a non-local address → 401 (as today).

**Choices for the owner.** (1) Sensitive apps: excluded (recommended) or approval per window with 2FA. (2) Consent per calling app and target app (recommended) or per calling app for every app.

## Owner actions after deploying this branch

1. `sudo rast packages path sync`. This rewrites `/etc/profile.d/rast-packages.sh` so non-root shells get `packages/imported-bin` after the system directories. RAST moves existing imported shims on start; root shells never see them.
2. The Terminal sandbox image rebuilds once on its next use (`src/sandbox/Dockerfile` adds `RAST_PACKAGES_IMPORTED_BIN` to `PATH`).
3. Studio is for active administrators only. A non-admin's projects are stopped and shown as "Owner Not Administrator"; an administrator can recreate them if they are still wanted.
4. Mail fetch accounts set to "the address each message was sent to": confirm the provider adds `Delivered-To` or `X-Original-To`. Otherwise give the account a fixed address.
5. SMTP receiving: messages with more than 8 DKIM signatures are refused, sender checks that run past 30 s defer the message, and at most 4 messages are in DATA at once. After deploying, Control Panel → Mail shows the last message each way brought in, with its outcome.
6. App window sessions work only from this server and for 12 hours. After deploying, open an app window through RAST AI once to confirm. (B4 changes this; see its rollout.)
7. Schema 31 → 32 (`login_lockouts`): back up `rast.db`, `secret.key` and `/etc/rast` before deploying. Existing account-wide lockouts end with the upgrade.
8. Enabling 2FA now asks for the password, and new recovery codes ask for a 2FA code (Control Panel → Profile, and the policy-required enrolment dialog). Scripts that call those two endpoints need the new fields.
9. Lockout is per address: Control Panel → Security describes it, and someone locked out at one address still signs in from another.

## Server checks (2026-12-02)

Read-only, approved by the owner; the database was opened with `sqlite3 -readonly 'file:/var/lib/rast/rast.db?mode=ro'`.

| Check | Result |
| --- | --- |
| `ls -la /var/lib/rast/packages/bin` | 16 links, all into `../runtimes/{rust,nodejs,go,php,python}/current/bin/` (cargo, cargo-clippy, cargo-fmt, clippy-driver, corepack, go, gofmt, node, npm, npx, php, pip3, python3, python3.14, rustc, rustfmt): official runtimes only, nothing named like a system command |
| `cat /etc/profile.d/rast-packages.sh` | the pre-`7a7d75d` script: prepends `/var/lib/rast/packages/bin` to every login shell's `PATH`, root's included (owner action 1 rewrites it) |
| `systemctl is-enabled` / `is-active rast-terminal.service` | enabled, active; `RAST_TERMINAL_PEER_USER=rast`; `/run/rast-terminal/helper.sock` is `root:rast 0660` |
| `systemctl show rast.service -p MemoryMax -p MemoryHigh` | `MemoryMax=1073741824` (1 GiB), `MemoryHigh=536870912` (512 MiB) |
| #37: non-admin `studio` allow rules (users / groups) | none / none |
| #37: Studio projects of non-admins | none (there are no Studio projects at all) |
| R1: third-party packages (`source = 'github'`) | none |
| C1: shares sharing one folder | none |
| Accounts | 2 active administrators, 3 active users |

These queries show the current state; a rule granted and later removed would not show. `SELECT created_at, username, action, object_id, detail FROM audit_logs WHERE action LIKE 'studio.%' OR object_id = 'studio' OR detail LIKE '%studio%' ORDER BY created_at;` covers the audit retention window if more certainty is wanted.

## Rotate if the checks say so

**Result of the 2026-12-02 checks: R1, R2 and C1 do not apply** (no non-admin Studio access or projects, no third-party packages, only official runtime links, no aliased shares). The conditions stay below for the record.

- **R1, master key and sessions:** if any non-admin ever held an effective `studio` grant or owned a Studio project (queries under #37), or any account other than an administrator installed a third-party (`source = 'github'`) package with checks (`SELECT id, source_repo FROM packages WHERE source = 'github';`), treat uid `rast`'s files as read.
  - Rotate `secret.key` following `docs/OPERATIONS.md` → Secrets and key rotation. This also ends every session.
  - Re-enter app secrets.
  - Rotate the credentials in `/etc/rast/rast.env`, the SMTP relay password, OAuth client secrets and provider API keys.
- **R2, root shells:** if third-party packages were installed before `7a7d75d`, list `ls -l /var/lib/rast/packages/bin` (before deploying). Any imported shim named like a system command (`ls`, `sudo`, `systemctl`, …) may have run as root in a login shell. In that case, assess the host for compromise.
- **C1, aliased shares:** `SELECT container_path, COUNT(*) FROM shares GROUP BY container_path HAVING COUNT(*) > 1;` Every row is a set of shares that read and write the same folder; give each its own folder.

## Re-audit after the fixes

- Mail compose: the allowlist parity between `sanitize.ts` and `safe_html.rs` (mXSS corpus), the draft scoping, and attachment headers.
- SMTP listener under load: the DATA slots, the disk reserve, and the DKIM cap and deferral.
- The package shim split: the profile script for root, sudo, non-root users and services; the sandbox image `PATH`; `separate_imported_shims` on upgrade.
- Window sessions: binding to the app grant and the server, the 12-hour cap, and the proxy/`trusted_proxies` interplay with `from_this_server`.
- Studio: the admin-only enforcement across every route and the owner checks; then #30/#38 and `env_clear` (#36).
- The host API file readers: parent-directory swaps (all of `safe_path`'s callers).
- B1–B3 as built (the step-up answers and the per-address lockout, including the in-memory per-account limiter across restarts); B4 once built.
- The needs-deployment leads still unchecked: #8, #15 (proxy side), #23, #24, #31, #33, #39.
