// Login (password + 2FA + QR device sign-in) and first-run setup screens.

import { ApiError, apiErrorMessage } from "../core/api";
import { h } from "../core/dom";
import {
  formField,
  passwordField,
  validatePassword,
  validateRequiredText,
  validateUsername,
  withButtonBusy,
} from "../core/forms";
import { formatDuration } from "../core/format";
import { iconSvg } from "../core/icons";
import type {
  Bootstrap,
  LoginResponse,
  LoginSuccessResponse,
  MeResponse,
  QrPollResponse,
  QrStartResponse,
} from "../core/types";
import { copyText } from "../core/ui";
import type { AuthOptions, ShellDeps } from "./shared";

const VERSION_FALLBACK = "";

async function finishAuthenticated(deps: ShellDeps, csrfToken: string): Promise<MeResponse> {
  deps.api.setCsrfToken(csrfToken);
  const me = await deps.api.get<MeResponse>("/api/auth/me");
  deps.api.setCsrfToken(me.csrfToken);
  deps.store.patch({
    user: me.user,
    features: me.features,
    csrfToken: me.csrfToken,
    sessionExpiresAt: me.sessionExpiresAt,
  });
  return me;
}

async function loginStepOne(
  deps: ShellDeps,
  username: string,
  password: string,
): Promise<{ kind: "ok"; me: MeResponse } | { kind: "2fa"; challengeToken: string; expiresAt: number }> {
  const response = await deps.api.post<LoginResponse>(
    "/api/auth/login",
    { username, password },
    { allowUnauthorized: true },
  );
  if (response.twoFactorRequired === true) {
    return {
      kind: "2fa",
      challengeToken: response.challengeToken,
      expiresAt: response.expiresAt,
    };
  }
  const me = await finishAuthenticated(deps, response.csrfToken);
  return { kind: "ok", me };
}

async function loginStepTwo(deps: ShellDeps, challengeToken: string, code: string): Promise<MeResponse> {
  const response = await deps.api.post<LoginSuccessResponse>(
    "/api/auth/login/2fa",
    { challengeToken, code },
    { allowUnauthorized: true },
  );
  return finishAuthenticated(deps, response.csrfToken);
}

function brandLockup(compact = false): HTMLElement {
  const mark = h("span", { class: compact ? "auth-mark auth-mark-sm" : "auth-mark" });
  mark.appendChild(iconSvg("logo", compact ? 22 : 30));
  return h(
    "div",
    { class: compact ? "auth-brand auth-brand-compact" : "auth-brand" },
    mark,
    h(
      "div",
      { class: "auth-brand-text" },
      h("div", { class: "auth-brand-name" }, "RAST"),
      h("div", { class: "auth-brand-sub" }, "Resource Administration & Storage Toolkit"),
    ),
  );
}

/** Shared split-screen layout used by login and setup. */
function renderAuthLayout(
  deps: ShellDeps,
  content: HTMLElement,
  options: { visualDetail?: string } = {},
): { card: HTMLElement; cardBody: HTMLElement } {
  const store = deps.store;
  deps.root.replaceChildren();
  deps.root.className = "auth-shell";

  const features: Array<{ icon: string; title: string; detail: string }> = [
    { icon: "files", title: "Files & shared folders", detail: "Browse, upload and manage server storage." },
    { icon: "users", title: "People & permissions", detail: "Accounts, quotas, 2FA security and audit logs." },
    { icon: "activity", title: "Live operations", detail: "Monitoring, containers and backups in one place." },
  ];
  const featureList = h("ul", { class: "auth-features" });
  for (const feature of features) {
    featureList.appendChild(
      h(
        "li",
        { class: "auth-feature" },
        h("span", { class: "auth-feature-icon" }, iconSvg(feature.icon, 18)),
        h(
          "span",
          { class: "auth-feature-text" },
          h("span", { class: "auth-feature-title" }, feature.title),
          h("span", { class: "auth-feature-detail" }, feature.detail),
        ),
      ),
    );
  }

  const visual = h(
    "div",
    { class: "auth-visual" },
    h("div", { class: "auth-visual-glow", ariaHidden: true }),
    brandLockup(),
    h(
      "p",
      { class: "auth-tagline" },
      options.visualDetail ?? "A calm, fast home for your self-hosted server. Everything stays on your hardware.",
    ),
    featureList,
    h("div", { class: "auth-visual-foot small faint" }, "Self-hosted · No telemetry · Original interface design"),
  );

  const card = h("div", { class: "auth-card" }, content);
  const version = store.get().version;
  const themeToggle = h("button", {
    class: "auth-theme-toggle",
    type: "button",
    ariaLabel: "Toggle dark and light mode",
    title: "Toggle dark and light mode",
    onClick: () => store.toggleTheme(),
  });
  const refreshTheme = () => {
    themeToggle.replaceChildren(iconSvg(store.get().theme === "dark" ? "sun" : "moon", 17));
    themeToggle.setAttribute(
      "aria-label",
      store.get().theme === "dark" ? "Switch to light mode" : "Switch to dark mode",
    );
  };
  refreshTheme();
  const unsubscribe = store.subscribe(refreshTheme);
  const detachCheck = window.setInterval(() => {
    if (!themeToggle.isConnected) {
      window.clearInterval(detachCheck);
      unsubscribe();
    }
  }, 1000);

  const panel = h(
    "div",
    { class: "auth-panel" },
    themeToggle,
    card,
    h(
      "div",
      { class: "auth-foot" },
      h("span", {}, version ? `RAST v${version}` : "RAST"),
      h("span", {}, "Sessions are secured with HttpOnly cookies"),
    ),
  );

  deps.root.appendChild(h("div", { class: "auth-layout" }, visual, panel));
  return { card, cardBody: card };
}

function alertBox(message?: string): HTMLElement {
  const alert = h("div", { class: "auth-alert", role: "alert", hidden: !message }, message ?? "");
  return alert;
}

function formatCodeSpaced(code: string): string {
  const clean = code.replace(/\D/g, "");
  return clean.length === 6 ? `${clean.slice(0, 3)} ${clean.slice(3)}` : code;
}

// ---------------------------------------------------------------------------
// Login (Password + 2FA + QR Device Sign-In)
// ---------------------------------------------------------------------------

export function renderLogin(deps: ShellDeps, options: AuthOptions): void {
  const version = deps.store.get().version || VERSION_FALLBACK;
  const hasQrApprovalParam = Boolean(new URLSearchParams(window.location.search).get("qr_login"));
  const notice =
    options.notice ??
    (hasQrApprovalParam
      ? "Sign in on this device first to review and approve the QR device sign-in request."
      : undefined);

  const titleEl = h("h1", { class: "auth-title" }, "Welcome back");
  const subtitleEl = h("div", { class: "auth-subtitle" }, "Sign in to your server workspace.");

  const alert = alertBox(notice ? "" : undefined);
  if (notice) {
    alert.className = "auth-alert auth-alert-info";
    alert.hidden = false;
    alert.textContent = notice;
  }

  // Mode switcher: Password | QR Code
  let mode: "password" | "qr" | "2fa" = "password";
  let pendingChallenge: { token: string; expiresAt: number; username: string } | null = null;

  const tabPassword = h(
    "button",
    { class: "auth-mode-btn is-active", type: "button", role: "tab", ariaSelected: true },
    iconSvg("key", 15),
    "Password",
  );
  const tabQr = h(
    "button",
    { class: "auth-mode-btn", type: "button", role: "tab", ariaSelected: false },
    iconSvg("qr", 15),
    "QR device login",
  );
  const modeTabs = h("div", { class: "auth-mode-tabs", role: "tablist" }, tabPassword, tabQr);

  // ---------------- Password form ----------------
  const usernameInput = h("input", {
    class: "input",
    type: "text",
    name: "username",
    autocomplete: "username",
    placeholder: "username",
    ariaLabel: "Username",
    spellcheck: false,
  });
  const usernameField = formField({ label: "Username", control: usernameInput, required: true });
  const password = passwordField({
    label: "Password",
    autocomplete: "current-password",
    placeholder: "password",
    showStrength: false,
    required: true,
  });
  const capsHint = h("div", { class: "auth-caps", hidden: true }, "Caps Lock is on");
  const submit = h(
    "button",
    { class: "btn btn-primary auth-submit", type: "submit" },
    iconSvg("arrowRight", 17),
    "Sign in",
  );

  const setCaps = (event: KeyboardEvent) => {
    const active = typeof event.getModifierState === "function" && event.getModifierState("CapsLock");
    capsHint.hidden = !active;
  };
  password.input.addEventListener("keydown", setCaps);
  password.input.addEventListener("keyup", setCaps);

  let lockTimer: number | undefined;
  let lockRemaining = 0;

  const startLockout = (seconds: number, message: string): void => {
    lockRemaining = Math.max(1, Math.round(seconds));
    submit.disabled = true;
    password.input.disabled = true;
    alert.className = "auth-alert auth-alert-warn";
    alert.hidden = false;
    const render = () => {
      if (!alert.isConnected) {
        if (lockTimer !== undefined) window.clearInterval(lockTimer);
        return;
      }
      alert.textContent = `${message} Try again in ${formatDuration(lockRemaining)}.`;
    };
    render();
    if (lockTimer !== undefined) window.clearInterval(lockTimer);
    lockTimer = window.setInterval(() => {
      lockRemaining -= 1;
      if (lockRemaining <= 0) {
        window.clearInterval(lockTimer);
        lockTimer = undefined;
        submit.disabled = false;
        password.input.disabled = false;
        alert.className = "auth-alert auth-alert-info";
        alert.textContent = "You can try signing in again now.";
        return;
      }
      render();
    }, 1000);
  };

  const passwordForm = h(
    "form",
    {
      class: "auth-form",
      noValidate: true,
      onSubmit: async (event) => {
        event.preventDefault();
        if (submit.disabled) return;
        usernameField.setError(null);
        password.setError(null);
        let invalid = false;
        if (!usernameInput.value.trim()) {
          usernameField.setError("Enter your username");
          invalid = true;
        }
        if (!password.value()) {
          password.setError("Enter your password");
          invalid = true;
        }
        if (invalid) {
          (usernameInput.value.trim() ? password.input : usernameInput).focus();
          return;
        }
        if (notice) {
          alert.hidden = true;
        }
        await withButtonBusy(submit, "Signing in…", async () => {
          try {
            const result = await loginStepOne(deps, usernameInput.value.trim(), password.value());
            if (result.kind === "2fa") {
              pendingChallenge = {
                token: result.challengeToken,
                expiresAt: result.expiresAt,
                username: usernameInput.value.trim(),
              };
              password.input.value = "";
              switchMode("2fa");
              return;
            }
            stopQrPolling();
            options.onAuthenticated(result.me);
          } catch (error) {
            if (error instanceof ApiError && error.isRateLimited) {
              startLockout(error.retryAfterSecs ?? 60, error.message || "Too many sign-in attempts.");
            } else if (error instanceof ApiError && error.isNetworkError) {
              alert.className = "auth-alert auth-alert-error";
              alert.hidden = false;
              alert.textContent = "Cannot reach the RAST server. Check your connection and try again.";
            } else {
              alert.className = "auth-alert auth-alert-error";
              alert.hidden = false;
              alert.textContent = apiErrorMessage(error);
              password.input.value = "";
              password.input.focus();
            }
          }
        });
      },
    },
    usernameField.el,
    password.el,
    capsHint,
    submit,
  );

  // ---------------- 2FA challenge form ----------------
  const totpInput = h("input", {
    class: "input mono auth-otp-input",
    type: "text",
    inputMode: "text",
    autocomplete: "one-time-code",
    placeholder: "123 456 or XXXX-XXXX",
    ariaLabel: "Two-factor authentication code",
    spellcheck: false,
  });
  const totpField = formField({
    label: "Authenticator or recovery code",
    control: totpInput,
    required: true,
    hint: "Enter the 6-digit code from your authenticator app, or an 8-character recovery code.",
  });
  const verifyBtn = h(
    "button",
    { class: "btn btn-primary auth-submit", type: "submit" },
    iconSvg("shield", 17),
    "Verify & sign in",
  );
  const backToPasswordBtn = h(
    "button",
    {
      class: "btn btn-ghost auth-back-btn",
      type: "button",
      onClick: () => {
        pendingChallenge = null;
        totpInput.value = "";
        totpField.setError(null);
        alert.hidden = true;
        switchMode("password");
      },
    },
    iconSvg("arrowLeft", 15),
    "Use a different account",
  );
  const twoFactorForm = h(
    "form",
    {
      class: "auth-form",
      hidden: true,
      noValidate: true,
      onSubmit: async (event) => {
        event.preventDefault();
        if (!pendingChallenge || verifyBtn.disabled) return;
        totpField.setError(null);
        const code = totpInput.value.trim();
        if (!code) {
          totpField.setError("Enter your 6-digit code or a recovery code");
          totpInput.focus();
          return;
        }
        alert.hidden = true;
        await withButtonBusy(verifyBtn, "Verifying…", async () => {
          try {
            const me = await loginStepTwo(deps, pendingChallenge!.token, code);
            stopQrPolling();
            options.onAuthenticated(me);
          } catch (error) {
            if (error instanceof ApiError && error.isRateLimited) {
              alert.className = "auth-alert auth-alert-warn";
              alert.hidden = false;
              alert.textContent = apiErrorMessage(error);
            } else {
              const msg = apiErrorMessage(error);
              alert.className = "auth-alert auth-alert-error";
              alert.hidden = false;
              alert.textContent = msg;
              if (/expired|too many invalid|sign in again/i.test(msg)) {
                pendingChallenge = null;
                totpInput.value = "";
                switchMode("password");
                alert.className = "auth-alert auth-alert-warn";
                alert.hidden = false;
                alert.textContent = msg;
                return;
              }
              totpInput.select();
              totpInput.focus();
            }
          }
        });
      },
    },
    totpField.el,
    verifyBtn,
    backToPasswordBtn,
  );

  // ---------------- QR device login panel ----------------
  const qrFrame = h("div", { class: "auth-qr-frame" });
  const qrCodeValue = h("div", { class: "auth-qr-code mono" }, "— — —");
  const qrCountdown = h("div", { class: "auth-qr-status small muted" }, "Generating QR code…");
  const qrRefreshBtn = h(
    "button",
    {
      class: "btn btn-secondary auth-qr-refresh",
      type: "button",
      hidden: true,
      onClick: () => void startQrSession(),
    },
    iconSvg("refresh", 15),
    "Generate new QR code",
  );
  const qrPanel = h(
    "div",
    { class: "auth-qr-panel", hidden: true },
    qrFrame,
    h(
      "div",
      { class: "auth-qr-code-box" },
      h("span", { class: "small muted" }, "Verification code"),
      qrCodeValue,
    ),
    qrCountdown,
    qrRefreshBtn,
    h(
      "div",
      { class: "auth-qr-steps small muted" },
      "Scan with a phone already signed in to RAST, or open Control Panel → Profile → Link a device and enter the 6-digit code.",
    ),
  );

  let qrActive: QrStartResponse | null = null;
  let qrPollTimer: number | undefined;
  let qrTickTimer: number | undefined;
  let qrInFlight = false;

  function stopQrPolling(): void {
    if (qrPollTimer !== undefined) {
      window.clearInterval(qrPollTimer);
      qrPollTimer = undefined;
    }
    if (qrTickTimer !== undefined) {
      window.clearInterval(qrTickTimer);
      qrTickTimer = undefined;
    }
    qrActive = null;
    qrInFlight = false;
  }

  function updateQrCountdown(): void {
    if (!qrActive) return;
    if (!qrPanel.isConnected || mode !== "qr") {
      stopQrPolling();
      return;
    }
    const leftSecs = Math.max(0, Math.ceil((qrActive.expiresAt - Date.now()) / 1000));
    if (leftSecs <= 0) {
      qrCountdown.textContent = "QR code expired.";
      qrRefreshBtn.hidden = false;
      qrFrame.classList.add("is-expired");
      stopQrPolling();
      return;
    }
    qrCountdown.textContent = `Waiting for approval · expires in ${formatDuration(leftSecs)}`;
  }

  async function pollQrOnce(): Promise<void> {
    if (!qrActive || qrInFlight || mode !== "qr" || !qrPanel.isConnected) return;
    qrInFlight = true;
    const current = qrActive;
    try {
      const res = await deps.api.post<QrPollResponse>(
        "/api/auth/qr/poll",
        { requestId: current.requestId, pollSecret: current.pollSecret },
        { allowUnauthorized: true },
      );
      if (qrActive?.requestId !== current.requestId) return;
      if (res.status === "approved") {
        stopQrPolling();
        qrCountdown.textContent = "Approved! Signing you in…";
        const me = await finishAuthenticated(deps, res.csrfToken);
        options.onAuthenticated(me);
        return;
      }
      if (res.status === "denied") {
        stopQrPolling();
        qrFrame.classList.add("is-expired");
        qrCountdown.textContent = "Sign-in request was denied on the other device.";
        qrRefreshBtn.hidden = false;
        return;
      }
      if (res.status === "expired") {
        stopQrPolling();
        qrFrame.classList.add("is-expired");
        qrCountdown.textContent = "QR code expired.";
        qrRefreshBtn.hidden = false;
      }
    } catch {
      // Transient network hiccup — keep polling until expiry.
    } finally {
      qrInFlight = false;
    }
  }

  async function startQrSession(): Promise<void> {
    stopQrPolling();
    alert.hidden = true;
    qrRefreshBtn.hidden = true;
    qrFrame.classList.remove("is-expired");
    qrFrame.replaceChildren(h("div", { class: "auth-qr-loading" }, h("span", { class: "spinner" })));
    qrCodeValue.textContent = "— — —";
    qrCountdown.textContent = "Generating QR code…";
    try {
      const started = await deps.api.post<QrStartResponse>("/api/auth/qr/start", undefined, {
        allowUnauthorized: true,
      });
      if (mode !== "qr" || !qrPanel.isConnected) return;
      qrActive = started;
      qrFrame.innerHTML = started.qrSvg;
      qrCodeValue.textContent = formatCodeSpaced(started.verificationCode);
      updateQrCountdown();
      qrTickTimer = window.setInterval(updateQrCountdown, 1000);
      qrPollTimer = window.setInterval(() => void pollQrOnce(), 2000);
    } catch (error) {
      qrFrame.replaceChildren();
      qrCountdown.textContent = apiErrorMessage(error);
      qrRefreshBtn.hidden = false;
    }
  }

  function switchMode(next: "password" | "qr" | "2fa"): void {
    mode = next;
    modeTabs.hidden = next === "2fa";
    tabPassword.classList.toggle("is-active", next === "password");
    tabPassword.setAttribute("aria-selected", String(next === "password"));
    tabQr.classList.toggle("is-active", next === "qr");
    tabQr.setAttribute("aria-selected", String(next === "qr"));

    passwordForm.hidden = next !== "password";
    twoFactorForm.hidden = next !== "2fa";
    qrPanel.hidden = next !== "qr";

    if (next === "password") {
      stopQrPolling();
      titleEl.textContent = "Welcome back";
      subtitleEl.textContent = "Sign in to your server workspace.";
      window.setTimeout(() => usernameInput.focus(), 30);
    } else if (next === "2fa") {
      stopQrPolling();
      titleEl.textContent = "Two-factor verification";
      subtitleEl.textContent = pendingChallenge
        ? `Confirm sign-in for @${pendingChallenge.username}.`
        : "Confirm your second factor.";
      window.setTimeout(() => totpInput.focus(), 30);
    } else {
      titleEl.textContent = "Sign in with QR";
      subtitleEl.textContent = "Approve from a device already signed in to RAST.";
      void startQrSession();
    }
  }

  tabPassword.addEventListener("click", () => {
    if (mode !== "password") {
      alert.hidden = true;
      switchMode("password");
    }
  });
  tabQr.addEventListener("click", () => {
    if (mode !== "qr") {
      switchMode("qr");
    }
  });

  const content = h(
    "div",
    { class: "auth-content" },
    h("div", { class: "auth-card-brand" }, brandLockup(true)),
    titleEl,
    subtitleEl,
    modeTabs,
    alert,
    passwordForm,
    twoFactorForm,
    qrPanel,
    h(
      "div",
      { class: "auth-hint small muted" },
      "No public registration — ask an administrator for an account.",
    ),
    h("div", { class: "auth-version small faint" }, version ? `RAST v${version}` : "RAST"),
  );
  renderAuthLayout(deps, content);
  window.setTimeout(() => usernameInput.focus(), 40);
}

// ---------------------------------------------------------------------------
// First-run setup
// ---------------------------------------------------------------------------

export function renderSetup(
  deps: ShellDeps,
  bootstrap: Bootstrap,
  options: { onAuthenticated(me: MeResponse): void },
): void {
  const tokenRequired = bootstrap.setupTokenRequired;
  const tokenInput = h("input", {
    class: "input mono",
    type: "text",
    autocomplete: "off",
    spellcheck: false,
    placeholder: "rast_setup_…",
    ariaLabel: "Setup token",
  });
  const tokenField = formField({
    label: "Setup token",
    control: tokenInput,
    required: tokenRequired,
    hint: tokenRequired
      ? "Generate one on the server with the command below, then paste it here."
      : "This server does not require a setup token.",
  });
  const command = "sudo -u rast rast setup-token";
  const copyCommand = h(
    "button",
    {
      class: "btn btn-sm auth-token-copy",
      type: "button",
      onClick: () => {
        void copyText(command).then((ok) => {
          copyCommand.textContent = ok ? "Copied" : "Copy failed";
          window.setTimeout(() => {
            copyCommand.replaceChildren(iconSvg("copy", 14), "Copy command");
          }, 1600);
        });
      },
    },
    iconSvg("copy", 14),
    "Copy command",
  );

  const usernameInput = h("input", {
    class: "input",
    type: "text",
    autocomplete: "username",
    value: "admin",
    ariaLabel: "Administrator username",
    spellcheck: false,
  });
  const usernameField = formField({
    label: "Administrator username",
    control: usernameInput,
    required: true,
    hint: "Letters, digits, dot, dash and underscore.",
  });
  const displayInput = h("input", {
    class: "input",
    type: "text",
    autocomplete: "name",
    value: "Administrator",
    ariaLabel: "Display name",
  });
  const displayField = formField({ label: "Display name", control: displayInput });
  const password = passwordField({
    label: "Password",
    autocomplete: "new-password",
    required: true,
    showStrength: true,
  });
  const confirm = h("input", {
    class: "input",
    type: "password",
    autocomplete: "new-password",
    ariaLabel: "Confirm password",
  });
  const confirmField = formField({ label: "Confirm password", control: confirm, required: true });
  const alert = alertBox();
  const submit = h(
    "button",
    { class: "btn btn-primary auth-submit", type: "submit" },
    iconSvg("shield", 17),
    "Create administrator",
  );

  const form = h(
    "form",
    {
      class: "auth-form",
      noValidate: true,
      onSubmit: async (event) => {
        event.preventDefault();
        if (submit.disabled) return;
        tokenField.setError(null);
        usernameField.setError(null);
        displayField.setError(null);
        password.setError(null);
        confirmField.setError(null);
        alert.hidden = true;
        let invalid = false;
        if (tokenRequired && !tokenInput.value.trim()) {
          tokenField.setError("Paste the setup token printed by the server command");
          invalid = true;
        }
        const usernameError = validateUsername(usernameInput.value);
        if (usernameError) {
          usernameField.setError(usernameError);
          invalid = true;
        }
        const displayError = displayInput.value.trim() ? validateRequiredText(displayInput.value, "Display name", 64) : null;
        if (displayError) {
          displayField.setError(displayError);
          invalid = true;
        }
        const passwordError = validatePassword(password.value());
        if (passwordError) {
          password.setError(passwordError);
          invalid = true;
        }
        if (password.value() !== confirm.value) {
          confirmField.setError("Passwords do not match");
          invalid = true;
        }
        if (invalid) return;

        await withButtonBusy(submit, "Creating administrator…", async () => {
          try {
            await deps.api.post(
              "/api/setup",
              {
                token: tokenRequired ? tokenInput.value.trim() : undefined,
                username: usernameInput.value.trim(),
                password: password.value(),
                displayName: displayInput.value.trim() || undefined,
              },
              { allowUnauthorized: true },
            );
            try {
              const res = await loginStepOne(deps, usernameInput.value.trim(), password.value());
              if (res.kind === "ok") {
                options.onAuthenticated(res.me);
                return;
              }
            } catch {
              /* fall through to login screen */
            }
            renderLogin(deps, {
              notice: "Administrator created. Sign in to continue.",
              onAuthenticated: options.onAuthenticated,
            });
          } catch (error) {
            if (error instanceof ApiError && (error.isForbidden || error.isConflict)) {
              if (error.code === "forbidden" && /setup has already been completed/i.test(error.message)) {
                renderLogin(deps, {
                  notice: "This server has already been set up. Sign in to continue.",
                  onAuthenticated: options.onAuthenticated,
                });
                return;
              }
              tokenField.setError(apiErrorMessage(error));
              tokenInput.focus();
              return;
            }
            alert.className = "auth-alert auth-alert-error";
            alert.hidden = false;
            alert.textContent = apiErrorMessage(error);
          }
        });
      },
    },
    tokenRequired ? tokenField.el : null,
    tokenRequired ? h("div", { class: "auth-token-hint" }, h("span", { class: "mono small" }, command), copyCommand) : null,
    h("div", { class: "auth-divider", role: "separator", ariaLabel: "Administrator account" }),
    usernameField.el,
    displayField.el,
    password.el,
    confirmField.el,
    alert,
    submit,
  );

  const content = h(
    "div",
    { class: "auth-content auth-content-setup" },
    h("div", { class: "auth-card-brand" }, brandLockup(true)),
    h("h1", { class: "auth-title" }, "Set up RAST"),
    h(
      "div",
      { class: "auth-subtitle" },
      bootstrap.version
        ? `Create the first administrator account for v${bootstrap.version}.`
        : "Create the first administrator account.",
    ),
    h(
      "div",
      { class: "auth-notice small" },
      "No administrator exists yet. This one-time setup creates the first admin account; later accounts are managed from the Control Panel.",
    ),
    form,
  );
  renderAuthLayout(deps, content, {
    visualDetail: "Welcome to your new server workspace. Create the first administrator account to begin.",
  });
  window.setTimeout(() => (tokenRequired ? tokenInput : usernameInput).focus(), 40);
}
