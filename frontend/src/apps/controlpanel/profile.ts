// Control Panel → Profile: identity, display name, password, two-factor
// authentication, QR device linking, and active sessions.

import { apiErrorMessage } from "../../core/api";
import { badge, card, iconButton, usageBar } from "../../core/components";
import { h } from "../../core/dom";
import { formatBytes, formatDateTime, relativeTime } from "../../core/format";
import { formField, passwordField, validatePassword, validateRequiredText, withButtonBusy } from "../../core/forms";
import { iconSvg } from "../../core/icons";
import type {
  MeResponse,
  QrInspectResponse,
  SessionInfo,
  TwoFactorSetupResponse,
  TwoFactorStatus,
} from "../../core/types";
import { confirmDialog, copyText, errorMessage, modal } from "../../core/ui";
import { debounceTask, getRealtime } from "../../core/realtime";
import { describeUserAgent, scrollToSection, type TabRenderContext } from "./common";

/** Each Control Panel profile page's "Revoke session" reopener (see below). */
const profileDialogs = new WeakMap<TabRenderContext, () => void>();

function formatSixDigitCode(code: string): string {
  const digits = code.replace(/\D/g, "");
  return digits.length === 6 ? `${digits.slice(0, 3)} ${digits.slice(3)}` : code;
}

function downloadRecoveryCodes(username: string, codes: string[]): void {
  const text = [
    `RAST Two-Factor Recovery Codes (@${username})`,
    `Generated: ${new Date().toISOString()}`,
    "Each code can be used once if you lose access to your authenticator app.",
    "",
    ...codes,
    "",
  ].join("\n");
  const blob = new Blob([text], { type: "text/plain;charset=utf-8" });
  const url = URL.createObjectURL(blob);
  const a = document.createElement("a");
  a.href = url;
  a.download = `rast-recovery-codes-${username}.txt`;
  a.click();
  window.setTimeout(() => URL.revokeObjectURL(url), 1000);
}

export async function renderProfileTab(tab: TabRenderContext): Promise<() => void> {
  const { ctx, host, actions } = tab;
  const me = await ctx.api.get<MeResponse>("/api/auth/me");
  const user = me.user;

  host.replaceChildren();
  actions.replaceChildren();
  const intro = h(
    "div",
    { class: "cp-intro" },
    h("h2", { class: "cp-intro-title" }, "Your profile"),
    h(
      "p",
      { class: "cp-intro-detail muted" },
      "Update how you appear on RAST, manage your password and two-factor authentication, link other devices with QR, and review where you are signed in.",
    ),
  );
  host.appendChild(intro);

  actions.appendChild(
    iconButton("refresh", "Refresh", () => {
      void reloadAll();
    }, { title: "Refresh profile" }),
  );

  // ---------------------------------------------------------------- identity
  const identity = h("div", { class: "identity" });
  const details = h("dl", { class: "kv compact" });
  const drawAccount = (u: MeResponse["user"]): void => {
    identity.replaceChildren(
      h("div", { class: "avatar avatar-xl" }, (u.displayName || u.username).slice(0, 1).toUpperCase()),
      h(
        "div",
        { class: "identity-text" },
        h("div", { class: "identity-name" }, u.displayName || u.username),
        h("div", { class: "identity-meta small muted" }, `@${u.username} · ${u.role === "admin" ? "Administrator" : "User"}`),
        h(
          "div",
          { class: "row wrap identity-badges" },
          badge(u.role === "admin" ? "Administrator" : "User", u.role === "admin" ? "info" : "neutral"),
          u.active ? badge("Active", "ok") : badge("Disabled", "neutral"),
          u.twoFactorEnabled ? badge("2FA enabled", "ok") : null,
          u.mustChangePassword ? badge("Password change required", "warn") : null,
        ),
      ),
    );
    details.replaceChildren(
      h("dt", {}, "Storage quota"),
      h("dd", {}, usageBar(u.usedBytes, u.quotaBytes, { unlimitedLabel: "no quota" })),
      h("dt", {}, "Last sign-in"),
      h("dd", {}, u.lastLoginAt ? `${relativeTime(u.lastLoginAt)} (${formatDateTime(u.lastLoginAt)})` : "Never"),
      h("dt", {}, "Account created"),
      h("dd", {}, formatDateTime(u.createdAt)),
      h("dt", {}, "Quota"),
      h("dd", {}, u.quotaBytes > 0 ? formatBytes(u.quotaBytes) : "Unlimited"),
    );
  };
  drawAccount(user);

  const accountCard = card({
    title: "Account",
    subtitle: "Read-only account details",
    children: [identity, details],
  });

  // ------------------------------------------------------------ display name
  const displayInput = h("input", {
    class: "input",
    type: "text",
    value: user.displayName,
    autocomplete: "name",
    ariaLabel: "Display name",
  });
  const displayField = formField({
    label: "Display name",
    control: displayInput,
    required: true,
    hint: "Shown in the taskbar, user menus and activity logs.",
  });
  const displaySaved = h("span", { class: "saved-note small", ariaLive: "polite" });
  const saveDisplay = h("button", { class: "btn btn-primary", type: "button" }, "Save profile");
  saveDisplay.addEventListener("click", () => {
    const error = validateRequiredText(displayInput.value, "Display name", 64);
    if (error) {
      displayField.setError(error);
      displayInput.focus();
      return;
    }
    displayField.setError(null);
    void withButtonBusy(saveDisplay, "Saving…", async () => {
      try {
        await ctx.api.patch(`/api/users/${user.id}`, { displayName: displayInput.value.trim() });
        await ctx.refreshUser();
        displaySaved.textContent = "Saved";
        window.setTimeout(() => {
          displaySaved.textContent = "";
        }, 2400);
        ctx.toast.success("Display name updated");
        void reloadIdentity();
      } catch (error) {
        displayField.setError(apiErrorMessage(error));
      }
    });
  });
  const displayCard = card({
    title: "Profile",
    subtitle: "How your name appears across the workspace",
    children: [displayField.el, h("div", { class: "row wrap form-actions" }, saveDisplay, displaySaved)],
  });

  // ---------------------------------------------------------------- password
  const current = h("input", {
    class: "input",
    type: "password",
    autocomplete: "current-password",
    ariaLabel: "Current password",
  });
  const currentField = formField({ label: "Current password", control: current, required: true });
  const next = passwordField({ label: "New password", autocomplete: "new-password", required: true, showStrength: true });
  const confirm = h("input", {
    class: "input",
    type: "password",
    autocomplete: "new-password",
    ariaLabel: "Confirm new password",
  });
  const confirmField = formField({ label: "Confirm new password", control: confirm, required: true });
  const passwordButton = h("button", { class: "btn btn-primary", type: "button" }, "Change password");
  passwordButton.addEventListener("click", () => {
    currentField.setError(null);
    next.setError(null);
    confirmField.setError(null);
    let invalid = false;
    if (!current.value) {
      currentField.setError("Enter your current password");
      invalid = true;
    }
    const policyError = validatePassword(next.value());
    if (policyError) {
      next.setError(policyError);
      invalid = true;
    }
    if (next.value() !== confirm.value) {
      confirmField.setError("Passwords do not match");
      invalid = true;
    }
    if (invalid) return;
    void withButtonBusy(passwordButton, "Updating…", async () => {
      try {
        await ctx.api.post("/api/auth/password", {
          currentPassword: current.value,
          newPassword: next.value(),
        });
        current.value = "";
        next.reset();
        confirm.value = "";
        ctx.toast.success("Password changed. Other sessions were signed out.");
        void loadSessions();
      } catch (error) {
        currentField.setError(apiErrorMessage(error));
      }
    });
  });
  const passwordCard = card({
    title: "Password",
    subtitle: "Changing your password signs out all other sessions",
    children: [
      currentField.el,
      next.el,
      confirmField.el,
      h("div", { class: "row wrap form-actions" }, passwordButton),
    ],
  });

  // ------------------------------------------------ two-factor authentication
  const twoFactorHost = h(
    "div",
    { class: "twofa-host" },
    h("div", { class: "loading-block" }, h("span", { class: "spinner" })),
  );
  const twoFactorCard = card({
    title: "Two-factor authentication (2FA)",
    subtitle: "Protect your account with an authenticator app and one-time recovery codes",
    children: [twoFactorHost],
  });
  twoFactorCard.id = "security";

  function showRecoveryCodesModal(codes: string[], title = "Save your recovery codes"): void {
    const grid = h("div", { class: "recovery-codes-grid" });
    for (const code of codes) {
      grid.appendChild(h("code", { class: "recovery-code-item mono" }, code));
    }
    const copyBtn = h(
      "button",
      {
        class: "btn btn-sm",
        type: "button",
        onClick: () => {
          void copyText(codes.join("\n")).then((ok) => {
            ctx.toast[ok ? "success" : "error"](ok ? "Recovery codes copied" : "Copy failed");
          });
        },
      },
      iconSvg("copy", 14),
      "Copy all",
    );
    const dlBtn = h(
      "button",
      {
        class: "btn btn-sm",
        type: "button",
        onClick: () => downloadRecoveryCodes(user.username, codes),
      },
      iconSvg("download", 14),
      "Download .txt",
    );
    modal({
      within: ctx.root,
      title,
      body: h(
        "div",
        { class: "twofa-modal-body" },
        h(
          "p",
          { class: "muted small" },
          "Store these one-time codes somewhere safe (like a password manager). They will not be shown again.",
        ),
        grid,
        h("div", { class: "row wrap gap-sm" }, copyBtn, dlBtn),
      ),
      actions: [{ label: "I saved them", variant: "primary", onClick: (close) => close() }],
    });
  }

  async function openEnableTwoFactorModal(): Promise<void> {
    let setup: TwoFactorSetupResponse;
    try {
      setup = await ctx.api.post<TwoFactorSetupResponse>("/api/auth/2fa/setup");
    } catch (error) {
      ctx.toast.error(apiErrorMessage(error));
      return;
    }

    const qrBox = h("div", { class: "twofa-qr-box" });
    qrBox.innerHTML = setup.qrSvg;

    const copySecretBtn = h(
      "button",
      {
        class: "btn btn-sm",
        type: "button",
        onClick: () => {
          void copyText(setup.secret).then((ok) => {
            ctx.toast[ok ? "success" : "error"](ok ? "Secret key copied" : "Copy failed");
          });
        },
      },
      iconSvg("copy", 14),
      "Copy key",
    );

    const codeInput = h("input", {
      class: "input mono auth-otp-input",
      type: "text",
      inputMode: "numeric",
      autocomplete: "one-time-code",
      placeholder: "123 456",
      ariaLabel: "6-digit authenticator code",
    });
    const codeField = formField({
      label: "Verify 6-digit code",
      control: codeInput,
      required: true,
      hint: "Enter the current 6-digit code shown in your authenticator app.",
    });

    const body = h(
      "div",
      { class: "twofa-modal-body" },
      h(
        "p",
        { class: "muted small" },
        "Scan this QR code with Google Authenticator, 1Password, Bitwarden, Authy or Apple Passwords.",
      ),
      qrBox,
      h(
        "div",
        { class: "twofa-secret-row" },
        h(
          "div",
          { class: "twofa-secret-text" },
          h("span", { class: "small muted" }, "Manual setup key"),
          h("code", { class: "mono small" }, setup.secret),
        ),
        copySecretBtn,
      ),
      codeField.el,
    );

    modal({
      within: ctx.root,
      title: "Enable two-factor authentication",
      body,
      actions: [
        { label: "Cancel", variant: "ghost", onClick: (close) => close() },
        {
          label: "Activate 2FA",
          variant: "primary",
          keepOpen: true,
          onClick: async (close) => {
            codeField.setError(null);
            const code = codeInput.value.trim();
            if (!code) {
              codeField.setError("Enter the 6-digit code from your app");
              codeInput.focus();
              return;
            }
            try {
              const res = await ctx.api.post<{ enabled: boolean; recoveryCodes: string[] }>(
                "/api/auth/2fa/confirm",
                { code },
              );
              close();
              ctx.toast.success("Two-factor authentication enabled");
              void reloadAll();
              showRecoveryCodesModal(res.recoveryCodes);
            } catch (error) {
              codeField.setError(apiErrorMessage(error));
              codeInput.select();
              codeInput.focus();
            }
          },
        },
      ],
    });
    window.setTimeout(() => codeInput.focus(), 60);
  }

  function openRegenerateCodesModal(): void {
    const pwInput = h("input", {
      class: "input",
      type: "password",
      autocomplete: "current-password",
      ariaLabel: "Current password",
    });
    const pwField = formField({
      label: "Current password",
      control: pwInput,
      required: true,
      hint: "Generating new recovery codes invalidates all previous unused codes.",
    });
    modal({
      within: ctx.root,
      title: "Regenerate recovery codes",
      body: h("div", { class: "twofa-modal-body" }, pwField.el),
      actions: [
        { label: "Cancel", variant: "ghost", onClick: (close) => close() },
        {
          label: "Regenerate codes",
          variant: "primary",
          keepOpen: true,
          onClick: async (close) => {
            pwField.setError(null);
            if (!pwInput.value) {
              pwField.setError("Enter your current password");
              pwInput.focus();
              return;
            }
            try {
              const res = await ctx.api.post<{ recoveryCodes: string[] }>(
                "/api/auth/2fa/recovery-codes",
                { password: pwInput.value },
              );
              close();
              ctx.toast.success("New recovery codes generated");
              void loadTwoFactor(true);
              showRecoveryCodesModal(res.recoveryCodes, "Your new recovery codes");
            } catch (error) {
              pwField.setError(apiErrorMessage(error));
              pwInput.focus();
            }
          },
        },
      ],
    });
    window.setTimeout(() => pwInput.focus(), 60);
  }

  function openDisableTwoFactorModal(): void {
    const pwInput = h("input", {
      class: "input",
      type: "password",
      autocomplete: "current-password",
      ariaLabel: "Current password",
    });
    const pwField = formField({ label: "Current password", control: pwInput, required: true });
    const codeInput = h("input", {
      class: "input mono auth-otp-input",
      type: "text",
      autocomplete: "one-time-code",
      placeholder: "123 456 or XXXX-XXXX",
      ariaLabel: "Authenticator or recovery code",
    });
    const codeField = formField({
      label: "Authenticator or recovery code",
      control: codeInput,
      required: true,
    });
    modal({
      within: ctx.root,
      title: "Disable two-factor authentication",
      body: h(
        "div",
        { class: "twofa-modal-body" },
        h("p", { class: "muted small" }, "Confirm your password and a valid 2FA code to turn off two-factor authentication."),
        pwField.el,
        codeField.el,
      ),
      actions: [
        { label: "Cancel", variant: "ghost", onClick: (close) => close() },
        {
          label: "Disable 2FA",
          variant: "danger",
          keepOpen: true,
          onClick: async (close) => {
            pwField.setError(null);
            codeField.setError(null);
            if (!pwInput.value) {
              pwField.setError("Enter your current password");
              pwInput.focus();
              return;
            }
            if (!codeInput.value.trim()) {
              codeField.setError("Enter a 6-digit or recovery code");
              codeInput.focus();
              return;
            }
            try {
              await ctx.api.post("/api/auth/2fa/disable", {
                password: pwInput.value,
                code: codeInput.value.trim(),
              });
              close();
              ctx.toast.success("Two-factor authentication disabled");
              void reloadAll();
            } catch (error) {
              codeField.setError(apiErrorMessage(error));
            }
          },
        },
      ],
    });
    window.setTimeout(() => pwInput.focus(), 60);
  }

  async function loadTwoFactor(quiet = false): Promise<void> {
    if (!quiet) {
      twoFactorHost.replaceChildren(h("div", { class: "loading-block" }, h("span", { class: "spinner" })));
    }
    try {
      const status = await ctx.api.get<TwoFactorStatus>("/api/auth/2fa");
      if (!status.enabled) {
        twoFactorHost.replaceChildren(
          h(
            "div",
            { class: "twofa-status-block" },
            h(
              "div",
              { class: "row wrap gap-sm" },
              badge("Not enabled", "neutral"),
              h("span", { class: "small muted" }, "Adds a 6-digit code check when signing in with your password."),
            ),
            h(
              "div",
              { class: "row wrap form-actions" },
              h(
                "button",
                {
                  class: "btn btn-primary",
                  type: "button",
                  onClick: () => void openEnableTwoFactorModal(),
                },
                iconSvg("shield", 15),
                "Enable 2FA",
              ),
            ),
          ),
        );
      } else {
        twoFactorHost.replaceChildren(
          h(
            "div",
            { class: "twofa-status-block" },
            h(
              "div",
              { class: "row wrap gap-sm" },
              badge("Enabled", "ok"),
              status.confirmedAt
                ? h("span", { class: "small muted" }, `Activated ${formatDateTime(status.confirmedAt)}`)
                : null,
            ),
            h(
              "dl",
              { class: "kv compact" },
              h("dt", {}, "Method"),
              h("dd", {}, "Authenticator app (TOTP)"),
              h("dt", {}, "Recovery codes"),
              h(
                "dd",
                {},
                status.recoveryCodesRemaining > 0
                  ? `${status.recoveryCodesRemaining} unused code${status.recoveryCodesRemaining === 1 ? "" : "s"} remaining`
                  : badge("None left — regenerate now", "warn"),
              ),
            ),
            h(
              "div",
              { class: "row wrap form-actions" },
              h(
                "button",
                { class: "btn btn-sm", type: "button", onClick: () => openRegenerateCodesModal() },
                iconSvg("refresh", 14),
                "Regenerate recovery codes",
              ),
              h(
                "button",
                { class: "btn btn-sm btn-danger", type: "button", onClick: () => openDisableTwoFactorModal() },
                "Disable 2FA",
              ),
            ),
          ),
        );
      }
    } catch (error) {
      if (quiet) return;
      twoFactorHost.replaceChildren(
        h(
          "div",
          { class: "error-state inline-state" },
          h("div", { class: "error-title" }, "Could not load 2FA status"),
          h("div", { class: "error-detail" }, errorMessage(error)),
          h("button", { class: "btn btn-sm", type: "button", onClick: () => void loadTwoFactor() }, "Retry"),
        ),
      );
    }
  }

  // ------------------------------------------------ QR device sign-in helper
  function openLinkDeviceModal(): void {
    const codeInput = h("input", {
      class: "input mono auth-otp-input",
      type: "text",
      inputMode: "numeric",
      placeholder: "123 456",
      ariaLabel: "6-digit code or scanned QR URL",
    });
    const codeField = formField({
      label: "6-digit code from the other device",
      control: codeInput,
      required: true,
      hint: "Open the RAST login page on the other device, choose “QR device login”, and enter its 6-digit code here (or paste the scanned URL).",
    });
    const preview = h("div", { class: "qr-link-preview", hidden: true });
    let inspected: QrInspectResponse | null = null;

    const inspectBtn = h(
      "button",
      {
        class: "btn btn-secondary btn-sm",
        type: "button",
        onClick: () => void inspectInput(),
      },
      iconSvg("search", 14),
      "Look up request",
    );

    async function inspectInput(): Promise<void> {
      codeField.setError(null);
      const raw = codeInput.value.trim();
      if (!raw) {
        codeField.setError("Enter the 6-digit code or paste the QR URL");
        codeInput.focus();
        return;
      }
      let query = "";
      try {
        if (/^https?:\/\//i.test(raw)) {
          const parsed = new URL(raw);
          const tok = parsed.searchParams.get("qr_login");
          if (tok) query = `token=${encodeURIComponent(tok)}`;
        }
      } catch {
        /* treat as code */
      }
      if (!query) {
        const digits = raw.replace(/\D/g, "");
        if (digits.length !== 6) {
          codeField.setError("Enter a valid 6-digit code or QR approval link");
          return;
        }
        query = `code=${encodeURIComponent(digits)}`;
      }
      await withButtonBusy(inspectBtn, "Checking…", async () => {
        try {
          const info = await ctx.api.get<QrInspectResponse>(`/api/auth/qr/inspect?${query}`);
          inspected = info;
          preview.hidden = false;
          preview.replaceChildren(
            h(
              "div",
              { class: "qr-approve-code-box" },
              h("span", { class: "small muted" }, "Matched code"),
              h("div", { class: "qr-approve-code mono" }, formatSixDigitCode(info.verificationCode)),
            ),
            h(
              "dl",
              { class: "kv compact" },
              h("dt", {}, "Device"),
              h("dd", {}, describeUserAgent(info.requesterUa)),
              h("dt", {}, "IP address"),
              h("dd", { class: "mono" }, info.requesterIp || "unknown"),
            ),
          );
        } catch (error) {
          inspected = null;
          preview.hidden = true;
          codeField.setError(apiErrorMessage(error));
        }
      });
    }

    codeInput.addEventListener("keydown", (event) => {
      if (event.key === "Enter") {
        event.preventDefault();
        void inspectInput();
      }
    });

    modal({
      within: ctx.root,
      title: "Sign in another device",
      body: h(
        "div",
        { class: "twofa-modal-body" },
        codeField.el,
        h("div", { class: "row wrap" }, inspectBtn),
        preview,
      ),
      actions: [
        { label: "Cancel", variant: "ghost", onClick: (close) => close() },
        {
          label: "Deny",
          variant: "danger",
          keepOpen: true,
          onClick: async (close) => {
            if (!inspected) {
              codeField.setError("Look up a pending request first");
              return;
            }
            try {
              await ctx.api.post("/api/auth/qr/respond", { requestId: inspected.requestId, approve: false });
              ctx.toast.success("Sign-in request denied");
              close();
            } catch (error) {
              codeField.setError(apiErrorMessage(error));
            }
          },
        },
        {
          label: "Approve sign-in",
          variant: "primary",
          keepOpen: true,
          onClick: async (close) => {
            if (!inspected) {
              await inspectInput();
              if (!inspected) return;
            }
            try {
              await ctx.api.post("/api/auth/qr/respond", { requestId: inspected.requestId, approve: true });
              ctx.toast.success("Other device approved and signed in");
              close();
              void loadSessions(true);
            } catch (error) {
              codeField.setError(apiErrorMessage(error));
            }
          },
        },
      ],
    });
    window.setTimeout(() => codeInput.focus(), 60);
  }

  // ---------------------------------------------------------------- sessions
  const sessionsCard = card({
    title: "Active sessions",
    subtitle: "Devices currently signed in to your account",
    actions: [
      h(
        "button",
        { class: "btn btn-sm", type: "button", onClick: () => openLinkDeviceModal() },
        iconSvg("qr", 14),
        "Link a device",
      ),
      iconButton("refresh", "Refresh sessions", () => void loadSessions(), { size: "sm" }),
      h(
        "button",
        { class: "btn btn-sm btn-danger", type: "button", onClick: () => void revokeOtherSessions() },
        "Sign out others",
      ),
    ],
    children: [h("div", { class: "sessions-host" }, h("div", { class: "loading-block" }, h("span", { class: "spinner" })))],
  });
  sessionsCard.id = "sessions";
  const sessionsHost = sessionsCard.querySelector<HTMLElement>(".sessions-host");

  // ------------------------------------------------------------------ layout
  const grid = h(
    "div",
    { class: "cp-grid" },
    accountCard,
    displayCard,
    passwordCard,
    twoFactorCard,
    h("div", { class: "cp-span-2" }, sessionsCard),
  );
  host.appendChild(grid);

  // -------------------------------------------------------------- behaviour
  async function loadSessions(quiet = false): Promise<void> {
    if (!sessionsHost) return;
    if (!quiet) sessionsHost.replaceChildren(h("div", { class: "loading-block" }, h("span", { class: "spinner" }), h("span", { class: "muted" }, "Loading sessions…")));
    try {
      const sessions = await ctx.api.get<SessionInfo[]>("/api/auth/sessions");
      sessionsHost.replaceChildren();
      if (sessions.length === 0) {
        sessionsHost.appendChild(h("div", { class: "table-empty" }, "No active sessions."));
        return;
      }
      const list = h("div", { class: "session-list", role: "list" });
      for (const session of sessions) {
        list.appendChild(sessionRow(session));
      }
      sessionsHost.appendChild(
        h(
          "div",
          {},
          h("div", { class: "small muted session-count" }, `${sessions.length} active session${sessions.length === 1 ? "" : "s"}`),
          list,
        ),
      );
    } catch (error) {
      if (quiet) return;
      sessionsHost.replaceChildren(
        h(
          "div",
          { class: "error-state inline-state" },
          h("div", { class: "error-title" }, "Could not load sessions"),
          h("div", { class: "error-detail" }, errorMessage(error)),
          h("button", { class: "btn btn-sm", type: "button", onClick: () => void loadSessions() }, "Retry"),
        ),
      );
    }
  }

  function sessionRow(session: SessionInfo): HTMLElement {
    const isCurrent = session.current === true;
    const revoke = h(
      "button",
      {
        class: "btn btn-sm btn-danger",
        type: "button",
        ariaLabel: "Revoke this session",
        onClick: () => void revokeSession(session),
      },
      "Revoke",
    );
    if (isCurrent) {
      revoke.disabled = true;
      revoke.title = "This is your current session. Use Sign out to end it.";
    }
    return h(
      "div",
      { class: "session-row", role: "listitem" },
      h("span", { class: "session-icon" }, iconSvg("monitor", 18)),
      h(
        "div",
        { class: "session-main" },
        h(
          "div",
          { class: "session-title" },
          describeUserAgent(session.userAgent),
          isCurrent ? badge("This device", "ok") : null,
        ),
        h(
          "div",
          { class: "session-meta small muted" },
          `${session.ip || "unknown IP"} · last active ${relativeTime(session.lastSeenAt)} · signed in ${formatDateTime(session.createdAt)}`,
        ),
      ),
      h("div", { class: "session-actions" }, revoke),
    );
  }

  async function revokeSession(session: SessionInfo): Promise<void> {
    const ok = await confirmDialog({
      title: "Revoke session",
      message: `Sign out the session from ${session.ip || "this device"}? The device will need to sign in again.`,
      confirmLabel: "Revoke session",
      danger: true,
      session: ctx.dialog("session-revoke", { sessionId: session.id }),
    });
    if (!ok) return;
    try {
      await ctx.api.del(`/api/auth/sessions/${encodeURIComponent(session.id)}`);
      ctx.toast.success("Session revoked");
      void loadSessions();
    } catch (error) {
      ctx.toast.error(apiErrorMessage(error));
    }
  }

  async function revokeOtherSessions(): Promise<void> {
    const ok = await confirmDialog({
      within: ctx.root,
      title: "Sign out other sessions",
      message: "Sign out every session except this one? Other devices will need to sign in again.",
      confirmLabel: "Sign out others",
      danger: true,
    });
    if (!ok) return;
    try {
      await ctx.api.del("/api/auth/sessions");
      ctx.toast.success("Other sessions signed out");
      void loadSessions();
    } catch (error) {
      ctx.toast.error(apiErrorMessage(error));
    }
  }

  async function reloadIdentity(): Promise<void> {
    try {
      const fresh = await ctx.api.get<MeResponse>("/api/auth/me");
      if (displayInput.value === user.displayName && document.activeElement !== displayInput) {
        displayInput.value = fresh.user.displayName;
      }
      Object.assign(user, fresh.user);
      drawAccount(user);
    } catch {
      /* tray already refreshed */
    }
  }

  async function reloadAll(): Promise<void> {
    await Promise.all([reloadIdentity(), loadTwoFactor(true), loadSessions()]);
  }

  profileDialogs.get(tab)?.();
  profileDialogs.set(
    tab,
    ctx.onDialog("session-revoke", (params) => {
      const sessionId = ((params ?? {}) as { sessionId?: unknown }).sessionId;
      if (typeof sessionId !== "string") return;
      void ctx.api
        .get<SessionInfo[]>("/api/auth/sessions")
        .then((sessions) => {
          const found = sessions.find((candidate) => candidate.id === sessionId);
          if (found) void revokeSession(found);
        })
        .catch(() => undefined);
    }),
  );

  const realtime = getRealtime(ctx.events);
  const refreshSessions = debounceTask(() => void loadSessions(true), 300);
  const refreshAccount = debounceTask(() => {
    void reloadIdentity();
    void loadTwoFactor(true);
  }, 300);
  const mine = (data: { userId?: number } | null | undefined): boolean => !data?.userId || data.userId === user.id;
  const stops = [
    realtime.on<{ userId?: number }>("session.changed", (data) => {
      if (mine(data)) refreshSessions.run();
    }),
    realtime.on<{ userId?: number }>("user.changed", (data) => {
      if (mine(data)) refreshAccount.run();
    }),
    realtime.on<{ userId?: number }>("file.quota", (data) => {
      if (mine(data)) refreshAccount.run();
    }),
    realtime.onResync(() => {
      refreshSessions.run();
      refreshAccount.run();
    }),
  ];

  await Promise.all([loadTwoFactor(), loadSessions()]);
  scrollToSection(host, tab.section);
  return () => {
    profileDialogs.get(tab)?.();
    profileDialogs.delete(tab);
    refreshSessions.cancel();
    refreshAccount.cancel();
    for (const stop of stops) stop();
  };
}
