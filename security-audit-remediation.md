# Security audit remediation: RAST run-1

- **Audit and triage:** `~/security-audit-skill/RAST/run-1/` (`findings.json`, `TRIAGE.md`; `#` below is the record index used there)
- **Branch:** `security/audit-fixes` in the worktree `/home/lufria/RAST-security-fixes`, based on `ef26a25` (main)
- **Scope of this pass:** code and tests in the worktree only. Nothing was pushed, deployed, restarted, rotated or reconfigured; production, the developer instance and the network were left as they were.

## How each fix was checked

Every `fix(security)` commit carries its audit fingerprint in an `Audit:` line and adds a regression test. Each test was run against the code before the fix (fix reverted, test kept) and failed there, then passed with the fix. Where a fix has two layers, a mutation run (one layer put back) confirmed the test pins each layer.

Gates at the head of the branch:

| Gate | Result |
| --- | --- |
| `cargo fmt --all -- --check` | clean |
| `cargo clippy --all-targets -- -D warnings` | clean |
| `cargo test --lib` | 609 passed, 4 ignored |
| `cargo test --test api_e2e` / `event_kinds` / `packages_e2e` | 64 / 2 / 9 passed |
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
| 4 | `apphost/window-session-unbound-user` | rejected as a vulnerability; hardening applied | `9260810`: `window_session_open` requires `proxy::may_open` for the target account and app, and a window session authenticates only from this server (loopback or the bind address) | `api_e2e::window_sessions_follow_the_app_grant_and_stay_on_the_server` | Triage evidence: the only token holder is official-catalog code running as uid `rast`, which can write a session row into `rast.db` directly (`src/packages/service.rs:1960-1967`, `deploy/rast.service:19-20,51`). Requiring the account's 2FA for window sessions is **blocked** (owner decision B4). |

### Medium

| # | Fingerprint | Status | Commit | Tests | Residual risk |
| --- | --- | --- | --- | --- | --- |
| 7 | `mail.fetch.recipient-headers-sender-controlled-routing` | fixed | `13a3eaf`: a fetch account without a fixed address delivers to the first address of the **topmost** `Delivered-To`/`X-Original-To`/… header only; without one, the message stays on the provider | `mail::fetch::tests::fetched_mail_goes_where_the_provider_delivered_it` | Behaviour change, documented in `docs/MAIL.md`: a provider that adds no envelope header leaves such mail on the provider (owner action 4). |
| 9 | `mail.thread.read.single-address-check` | fixed | `b2e2ab1`: `store::thread`/`threads` filter rows to the viewer's held addresses before marking seen and before serialising | `api_e2e::conversations_show_only_held_addresses` | None beyond the address-holding model. |
| 12 | `src/api/auth.rs:change-password:unthrottled-current-password-check` | fixed | `04e830e`: password change, recovery-code regeneration and 2FA-off count each current-password check against the account's sign-in limiter (10 per 15 min, then 429); Argon2 verify moved to a blocking thread | `api_e2e::password_change_guesses_are_limited` | The limiter is in memory (a restart clears it) and is shared with sign-in for that username, so ten bad tries from a session also hold off sign-in for 15 minutes. |
| 16 | `src/api/auth.rs:two_factor_regenerate:password-only` | **blocked** (B1) | none | none | Regeneration now has the #12 attempt limit; it still accepts the password alone. |
| 17 | `src/api/auth.rs:two_factor_setup:session-only-enrollment` | **blocked** (B2) | none | none | A stolen session can still enrol a second factor. |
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
| 13 | `src/api/auth.rs:login:account-wide-lockout` | **blocked** (B3) | none | none | Five anonymous failures still lock an account for everyone, by the current lockout design. |
| 14 | `src/api/auth.rs:login:success-resets-ip-limiter` | fixed | `8d03d7a`: a successful sign-in takes back only its own attempt (`RateLimiter::forget_one`); earlier failures still count | `api_e2e::signing_in_never_forgives_an_addresss_failures` | None noted. |
| 29 | `src/security/autoblock.rs:signed_in-address-failure-budget-reset` | fixed | `8d03d7a`: Auto Block keeps an address's failures after a sign-in (`autoblock::signed_in` removed) | same test (mutation-checked) | None noted. |
| 19 | `src/api/mail.rs:thread:state-changing-get-bypasses-csrf` | fixed | `e04129f`: the read mark is set only for `Sec-Fetch-Site: same-origin`/`none`, or when the header is absent (API clients) | `api_e2e::only_rast_itself_marks_a_conversation_read` | Old browsers that never send `Sec-Fetch-Site` behave as before. |
| 30 | `src/studio/serve.rs:proxy_to_loopback:set-cookie-passthrough` | deferred | none | none | Subsumed by #35: only administrators run Studio code now, and an administrator's `/app` page already runs same-origin script. Cheap follow-up: drop upstream `Set-Cookie: rast_session…` in `serve.rs`. |
| 38 | `studio/serve.rs:public_dir_symlink_escape` | deferred | none | none | Subsumed by #35. What remains is accidental publication by an administrator. Follow-up: anchor `publicDir` at the canonical project folder. |
| 21 | `src/apphost/host_api.rs:event-and-audit-prefix-shadowing` | rejected | none | none | Triage evidence: the actor is an official app server with RAST's own rights; it can revoke sessions and write audit rows in `rast.db` directly (`host_api.rs:422-444`). |

### Needs-validation leads

Paths below assume the defaults (`/var/lib/rast`, `/etc/rast`); every command only reads. `sqlite3` runs as `rast` (`sudo -u rast sqlite3 /var/lib/rast/rast.db "<query>"`).

| # | Fingerprint | Status | Evidence or exact owner check |
| --- | --- | --- | --- |
| 6 | `mail.auth-results.bottom-most-header-wins` | **fixed** (`b78ae41`, test `mail::store::tests::the_newest_authentication_results_decides`) | The source defect is verified: `mail-parser 0.11.9` `header_raw` is `iter().rev().find`, so both readers took the bottom-most header. The fix reads the topmost header and holds whatever the provider does. Optional check: send yourself a message carrying a hand-written `Authentication-Results: mx.cloudflare.net; dmarc=pass` and see whether the provider's copy keeps it. |
| 8 | `mail.outbox.direct.mx-private-target` | needs-deployment | `SELECT value FROM settings WHERE key = 'mail.send_mode';` A value of `direct` means exposed: outbound delivery then connects to whatever MX a recipient domain names, private addresses included. `relay`, `off` or no row means not exposed. |
| 15 | `src/api/auth.rs:login:unbounded-concurrent-argon2` | needs-deployment | `systemctl show rast -p MemoryMax -p MemoryHigh -p MemorySwapMax`; `systemctl cat rast` (drop-ins); `free -h`; `ps -o rss= -C rast`; `grep -n trusted_proxies /etc/rast/rast.toml`; the reverse proxy's or tunnel's concurrency limit. Exposure grows with the number of client addresses an attacker can present (wide `trusted_proxies`) and shrinks with a low `MemoryMax` plus a proxy concurrency cap. |
| 23 | `src/apphost/proxy.rs:may_open:read-only-grant-ignored` | needs-deployment | `SELECT id, type, source FROM packages WHERE id IN ('applications','backup');` No rows means not exposed. If a row exists, check whether that app's manifest declares a server and how the app gates writes for read-only accounts. |
| 24 | `src/auth/mod.rs:client_ip:cf-connecting-ip-precedence` | needs-deployment | `systemctl is-active cloudflared`; `grep -n -A3 trusted_proxies /etc/rast/rast.toml`; `ss -ltnp 'sport = :8720'`; `grep -rni cf-connecting-ip /etc/nginx /etc/caddy 2>/dev/null`. Exposed when a trusted proxy forwards a client-supplied `CF-Connecting-IP`, or when port 8720 is reachable from a trusted-proxy range by anyone other than the proxy. |
| 31 | `src/studio/serve.rs:serve_static_from_dir:private-static-public-cache` | needs-deployment | Cloudflare dashboard → Caching → Cache Rules: any rule caching `/app/*` regardless of cookies. Signed out, run `curl -sI https://<rast host>/app/<private-slug>/<file>.js` twice and look for `cf-cache-status: HIT` on the second call. |
| 33 | `src/update.rs:run:unauthenticated-release-artifact` | needs-deployment | The updater trusts `SHA256SUMS` from the same GitHub release (`src/update.rs:87-151`), so the boundary is the repository. Check: `gh api repos/Enricko/rast/rulesets` (a tag ruleset covering `v*` that restricts create, update and delete); `gh api repos/Enricko/rast/collaborators --jq '.[]\|[.login,.role_name]'` (who can push tags or edit releases); Settings → General → Releases → release immutability; 2FA on every account with write access. Signed releases or attestations would make this hold without those settings. |
| 37 | `studio-runner:start:root-helper-peer-uid-confused-deputy` | needs-deployment (non-admin path closed by `284dd8c`) | `systemctl is-enabled rast-terminal.service`; `systemctl cat rast-terminal.service` (`User=` or peer drop-ins). Past exposure (decides rotation R1): `SELECT u.username FROM user_app_rules r JOIN users u ON u.id = r.user_id WHERE r.app_id = 'studio' AND r.rule = 'allow' AND u.role != 'admin';`, `SELECT g.name FROM group_app_rules r JOIN groups g ON g.id = r.group_id WHERE r.app_id = 'studio' AND r.rule = 'allow';`, `SELECT p.name, u.username FROM sandbox_projects p JOIN users u ON u.id = p.owner_id WHERE u.role != 'admin';`. |
| 39 | `web-window/postMessage/frame-document-identity` | needs-deployment | In the official web-app release bundles (rast-packages builds), look for code that navigates its own frame to a third-party HTTPS origin (`location.href`/`assign`/`replace`, `window.open(..., "_self")`). None means not exposed; any such app lets that origin's page talk to the bridge (`web-bridge.ts:218` posts with `"*"`). |
| 2 | `apphost/terminal-run-non-admin-root` | rejected (already controlled) | The caller is an official app server running as uid `rast`, and the helper accepts uid `rast` peers on its `0660 root:rast` socket (`src/terminal/helper.rs:1236-1238,1282-1285`), so the host API is not the boundary. Residual: RAST AI's own role check (outside this repo). |
| 32 | `src/terminal/helper.rs:serve:caller-asserted-session-owner` | rejected (already controlled) | Only uid `rast` or root can connect. The one lower-trust route to that uid was Studio, which is now admin-only (`284dd8c`). |
| 36 | `studio-runner:start:inherited-service-environment` | rejected (subsumed by #35) | The same-uid child could already read `/proc/<rast pid>/environ`, `secret.key` and `rast.db`. `env_clear` in `src/studio/runner.rs` remains worthwhile hygiene. |

## Decisions for the owner (blocked items)

- **B1 (#16):** require a second-factor `code` on `POST /api/auth/2fa/recovery-codes`, as `POST /api/auth/2fa/disable` already does. This adds a required request field, so API clients that call it without one would break.
- **B2 (#17):** require the current `password` on `POST /api/auth/2fa/confirm` (enrolment). This is also a new required field.
- **B3 (#13):** choose the lockout shape: per account (today), per account and address, or a lockout that a correct password plus second factor can clear.
- **B4 (#4 hardening):** require the account's 2FA before an app mints a window session. That would stop RAST AI's headless server windows for 2FA accounts unless a separate path is designed.

## Owner actions after deploying this branch

1. `sudo rast packages path sync`. This rewrites `/etc/profile.d/rast-packages.sh` so non-root shells get `packages/imported-bin` after the system directories. RAST moves existing imported shims on start; root shells never see them.
2. The Terminal sandbox image rebuilds once on its next use (`src/sandbox/Dockerfile` adds `RAST_PACKAGES_IMPORTED_BIN` to `PATH`).
3. Studio is for active administrators only. A non-admin's projects are stopped and shown as "Owner Not Administrator"; an administrator can recreate them if they are still wanted.
4. Mail fetch accounts set to "the address each message was sent to": confirm the provider adds `Delivered-To` or `X-Original-To`. Otherwise give the account a fixed address.
5. SMTP receiving: messages with more than 8 DKIM signatures are refused, sender checks that run past 30 s defer the message, and at most 4 messages are in DATA at once. After deploying, Control Panel → Mail shows the last message each way brought in, with its outcome.
6. App window sessions work only from this server and for 12 hours. After deploying, open an app window through RAST AI once to confirm.

## Rotate if the checks say so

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
- The blocked items B1–B4 once decided, and the needs-deployment leads once their checks are run.
