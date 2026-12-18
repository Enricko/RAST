// Shell-level dialogs: forced password change, keyboard shortcuts, about and
// the desktop wallpaper picker.

import { apiErrorMessage } from "../core/api";
import {
  bindingFromEvent,
  CUSTOMIZABLE_ACTIONS,
  formatBinding,
  loadCustomKeybindings,
  resetCustomKeybindings,
  saveCustomKeybindings,
  type CustomKeybindings,
} from "../core/desktop-shortcuts";
import { h } from "../core/dom";
import { formField, passwordField, validatePassword } from "../core/forms";
import { iconSvg } from "../core/icons";
import { osKeyLabel } from "../core/os-key";
import type { ToastCenter } from "../core/toast";
import type { MeResponse, TwoFactorSetupResponse, User } from "../core/types";
import { copyText, modal } from "../core/ui";
import type { ShellDeps } from "./shared";

/** Blocking dialog shown when the account has mustChangePassword set. */
export function forcePasswordChange(
  deps: ShellDeps,
  toast: ToastCenter,
  options: { onDone?: (user: User) => void } = {},
): void {
  const current = h("input", {
    class: "input",
    type: "password",
    autocomplete: "current-password",
    placeholder: "Current password",
  });
  const currentField = formField({ label: "Current password", control: current, required: true });
  const next = passwordField({
    label: "New password",
    autocomplete: "new-password",
    required: true,
    showStrength: true,
  });
  const confirm = h("input", {
    class: "input",
    type: "password",
    autocomplete: "new-password",
    placeholder: "Repeat new password",
  });
  const confirmField = formField({ label: "Confirm new password", control: confirm, required: true });
  const alert = h("div", { class: "banner banner-warn", hidden: true });
  const body = h(
    "div",
    { class: "col" },
    h(
      "p",
      { class: "muted" },
      "Your administrator requires a new password before you continue. The new password must satisfy the server policy shown below.",
    ),
    currentField.el,
    next.el,
    confirmField.el,
    alert,
  );

  modal({
    title: "Set a new password",
    body,
    dismissible: false,
    actions: [
      {
        label: "Update password",
        variant: "primary",
        keepOpen: true,
        onClick: async (closeModal) => {
          currentField.setError(null);
          next.setError(null);
          confirmField.setError(null);
          alert.hidden = true;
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
          try {
            await deps.api.post("/api/auth/password", {
              currentPassword: current.value,
              newPassword: next.value(),
            });
            const me = await deps.api.get<MeResponse>("/api/auth/me");
            deps.api.setCsrfToken(me.csrfToken);
            deps.store.patch({
              user: me.user,
              features: me.features,
              csrfToken: me.csrfToken,
              sessionExpiresAt: me.sessionExpiresAt,
            });
            toast.success("Password updated");
            closeModal();
            options.onDone?.(me.user);
          } catch (error) {
            alert.hidden = false;
            alert.textContent = apiErrorMessage(error);
            throw error;
          }
        },
      },
    ],
  });
  window.setTimeout(() => current.focus(), 40);
}


/** Blocking dialog shown when server policy requires 2FA before using RAST. */
export function forceTwoFactorSetup(
  deps: ShellDeps,
  toast: ToastCenter,
  options: { onDone?: (user: User) => void; onSignOut?: () => void } = {},
): void {
  const stage = h(
    "div",
    { class: "twofa-modal-body" },
    h("div", { class: "loading-block" }, h("span", { class: "spinner" }), "Preparing authenticator setup…"),
  );
  const alert = h("div", { class: "banner banner-error", hidden: true, role: "alert" });
  const body = h(
    "div",
    { class: "twofa-modal-body" },
    h(
      "p",
      { class: "muted small" },
      "Your server administrator requires two-factor authentication before you can access RAST. Scan the QR code with Google Authenticator, Microsoft Authenticator, or another TOTP app, then enter the 6-digit code and your current password below.",
    ),
    stage,
    alert,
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
    label: "Enter 6-digit code to activate",
    control: codeInput,
    required: true,
  });
  // The server asks for the password too: a session alone cannot turn 2FA on.
  const passwordInput = h("input", {
    class: "input",
    type: "password",
    autocomplete: "current-password",
    ariaLabel: "Current password",
  });
  const passwordField = formField({
    label: "Current password",
    control: passwordInput,
    required: true,
  });

  let setupReady = false;
  let completed = false;

  const showRecoveryModal = (username: string, codes: string[], updatedUser: User) => {
    const grid = h(
      "div",
      { class: "recovery-codes-grid" },
      ...codes.map((c) => h("code", { class: "recovery-code-item mono" }, c)),
    );
    const downloadCodes = () => {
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
      document.body.appendChild(a);
      a.click();
      a.remove();
      URL.revokeObjectURL(url);
    };

    modal({
      title: "Save your recovery codes",
      dismissible: false,
      body: h(
        "div",
        { class: "twofa-modal-body" },
        h(
          "div",
          { class: "banner banner-warn" },
          "Store these one-time recovery codes in a safe place. They will not be shown again.",
        ),
        grid,
      ),
      actions: [
        {
          label: "Copy all",
          variant: "ghost",
          keepOpen: true,
          onClick: async () => {
            await copyText(codes.join("\n"));
            toast.success("Recovery codes copied");
          },
        },
        {
          label: "Download .txt",
          variant: "ghost",
          keepOpen: true,
          onClick: () => {
            downloadCodes();
            toast.success("Recovery codes downloaded");
          },
        },
        {
          label: "Continue to RAST",
          variant: "primary",
          onClick: (closeRecovery) => {
            closeRecovery();
            options.onDone?.(updatedUser);
          },
        },
      ],
    });
  };

  modal({
    title: "Two-factor authentication required",
    body,
    dismissible: false,
    actions: [
      ...(options.onSignOut
        ? [
            {
              label: "Sign out",
              variant: "ghost" as const,
              onClick: (closeModal: () => void) => {
                closeModal();
                options.onSignOut?.();
              },
            },
          ]
        : []),
      {
        label: "Verify & activate 2FA",
        variant: "primary",
        keepOpen: true,
        onClick: async (closeModal) => {
          if (!setupReady || completed) return;
          codeField.setError(null);
          passwordField.setError(null);
          alert.hidden = true;
          const code = codeInput.value.trim();
          if (!code) {
            codeField.setError("Enter the 6-digit code from your authenticator app");
            codeInput.focus();
            return;
          }
          if (!passwordInput.value) {
            passwordField.setError("Enter your current password");
            passwordInput.focus();
            return;
          }
          try {
            const res = await deps.api.post<{ enabled: boolean; recoveryCodes: string[] }>(
              "/api/auth/2fa/confirm",
              { code, password: passwordInput.value },
            );
            completed = true;
            const me = await deps.api.get<MeResponse>("/api/auth/me");
            deps.api.setCsrfToken(me.csrfToken);
            deps.store.patch({
              user: me.user,
              features: me.features,
              csrfToken: me.csrfToken,
              sessionExpiresAt: me.sessionExpiresAt,
            });
            toast.success("Two-factor authentication enabled");
            closeModal();
            showRecoveryModal(me.user.username, res.recoveryCodes, me.user);
          } catch (error) {
            if (/password/i.test(apiErrorMessage(error))) {
              passwordField.setError(apiErrorMessage(error));
              passwordInput.select();
              passwordInput.focus();
            } else {
              codeField.setError(apiErrorMessage(error));
              codeInput.select();
              codeInput.focus();
            }
          }
        },
      },
    ],
  });

  void deps.api
    .post<TwoFactorSetupResponse>("/api/auth/2fa/setup")
    .then((setup) => {
      setupReady = true;
      const qrBox = h("div", { class: "twofa-qr-box" });
      qrBox.innerHTML = setup.qrSvg;
      const copyKeyBtn = h(
        "button",
        {
          class: "btn btn-sm",
          type: "button",
          onClick: async () => {
            await copyText(setup.secret);
            toast.success("Setup key copied");
          },
        },
        iconSvg("copy", 14),
        "Copy key",
      );
      stage.replaceChildren(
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
          copyKeyBtn,
        ),
        codeField.el,
        passwordField.el,
      );
      window.setTimeout(() => codeInput.focus(), 50);
    })
    .catch((error) => {
      alert.hidden = false;
      alert.textContent = apiErrorMessage(error);
      stage.replaceChildren();
    });
}

const SHORTCUT_GROUPS: Array<{ title: string; items: Array<{ keys: string[]; label: string }> }> = [
  {
    title: "Window switching (Windows & macOS)",
    items: [
      { keys: ["Shift", "Tab"], label: "Switch windows (hold Shift, tap Tab, release to open)" },
      { keys: ["Ctrl", "Shift", "P"], label: "Open Global Command Palette (also Alt+K, or Ctrl+K on desktop)" },
      { keys: ["Alt", "Tab"], label: "Switch windows (or Alt+` / Alt+Q in any browser; Shift reverses)" },
      { keys: ["Ctrl", "Alt", "Tab"], label: "Open Task View / Mission Control (also Ctrl+↑ or Win+Tab)" },
      { keys: ["Alt", "D"], label: "Show desktop / restore windows (also Win+D / Win+M)" },
      { keys: ["Alt", "1–9"], label: "Switch to or launch the 1st–9th taskbar app (also Win+1–9)" },
      { keys: ["Alt", "W"], label: "Close the focused window (also Alt+F4)" },
      { keys: ["Alt", "M"], label: "Minimize the focused window" },
    ],
  },
  {
    title: "Window snapping",
    items: [
      { keys: ["Alt", "Shift", "← / →"], label: "Snap window to left or right half (also Ctrl+Alt+← / → or Win+← / →)" },
      { keys: ["Alt", "Shift", "↑ / ↓"], label: "Maximize window, or restore / minimize it (also Win+↑ / ↓)" },
      { keys: ["Ctrl", "Alt", "U / I / J / K"], label: "Snap window to top-left, top-right, bottom-left or bottom-right quarter" },
      { keys: ["Ctrl", "Alt", "Enter"], label: "Maximize or restore the focused window" },
      { keys: ["Double-click"], label: "Maximize or restore a window title bar" },
    ],
  },
  {
    title: "Desktop & menus",
    items: [
      { keys: ["Ctrl", "Space"], label: "Open the start menu and application search (also Alt+Space)" },
      {
        keys: [osKeyLabel()],
        label: "Tap to open or close the start menu (⌘ Cmd on a Mac, the Windows key on Windows)",
      },
      { keys: ["Ctrl", "Shift", "F"], label: "Full screen on or off (Esc also leaves it)" },
      { keys: ["?"], label: "Show this keyboard shortcuts dialog" },
      { keys: ["Esc"], label: "Close menus, dialogs, Task View and popovers" },
      { keys: ["Alt", "↑ ↓ ← →"], label: "Move the selected desktop icon or taskbar button" },
    ],
  },
];

export function showShortcutsDialog(options?: {
  onChange?: () => void;
  onToggleFullscreen?: () => void;
  fullscreenSupported?: boolean;
}): void {
  let bindings: CustomKeybindings = loadCustomKeybindings();
  let recordingId: string | null = null;
  let stopCapture: (() => void) | null = null;

  const customList = h("div", { class: "shortcut-list shortcut-custom-list" });
  const renderCustom = (): void => {
    customList.replaceChildren(
      ...CUSTOMIZABLE_ACTIONS.map((def) => {
        const bound = bindings[def.id];
        const isRec = recordingId === def.id;
        const recBtn = h(
          "button",
          {
            class: `btn btn-sm${isRec ? " btn-primary" : ""}`,
            type: "button",
            onClick: () => {
              stopCapture?.();
              if (isRec) {
                recordingId = null;
                renderCustom();
                return;
              }
              recordingId = def.id;
              renderCustom();
              const onKey = (ev: KeyboardEvent): void => {
                ev.preventDefault();
                ev.stopPropagation();
                if (ev.key === "Escape") {
                  recordingId = null;
                  stopCapture?.();
                  renderCustom();
                  return;
                }
                const parsed = bindingFromEvent(ev);
                if (!parsed) return;
                bindings = { ...bindings, [def.id]: parsed };
                saveCustomKeybindings(bindings);
                recordingId = null;
                stopCapture?.();
                options?.onChange?.();
                renderCustom();
              };
              window.addEventListener("keydown", onKey, true);
              stopCapture = () => {
                window.removeEventListener("keydown", onKey, true);
                stopCapture = null;
              };
            },
          },
          isRec ? "Press keys… (Esc)" : bound ? formatBinding(bound) : "Set key",
        );
        const clearBtn = bound
          ? h(
              "button",
              {
                class: "btn btn-sm btn-ghost",
                type: "button",
                title: "Reset to default",
                onClick: () => {
                  const next = { ...bindings };
                  delete next[def.id];
                  bindings = next;
                  saveCustomKeybindings(bindings);
                  options?.onChange?.();
                  renderCustom();
                },
              },
              "×",
            )
          : null;
        return h(
          "div",
          { class: "shortcut-row shortcut-custom-row" },
          h("span", { class: "shortcut-label" }, def.label, h("span", { class: "muted small" }, ` (${def.defaultHint})`)),
          h("span", { class: "shortcut-custom-actions" }, recBtn, clearBtn),
        );
      }),
    );
  };
  renderCustom();

  const sections = SHORTCUT_GROUPS.map((group) => {
    const list = h("div", { class: "shortcut-list" });
    for (const shortcut of group.items) {
      list.appendChild(
        h(
          "div",
          { class: "shortcut-row" },
          h("span", { class: "shortcut-keys" }, ...shortcut.keys.map((key) => h("kbd", {}, key))),
          h("span", { class: "shortcut-label" }, shortcut.label),
        ),
      );
    }
    return h("section", { class: "shortcut-section" }, h("h4", { class: "shortcut-section-title" }, group.title), list);
  });

  const resetAllBtn = h(
    "button",
    {
      class: "btn btn-sm btn-ghost",
      type: "button",
      onClick: () => {
        stopCapture?.();
        recordingId = null;
        bindings = {};
        resetCustomKeybindings();
        options?.onChange?.();
        renderCustom();
      },
    },
    "Reset defaults",
  );

  const fsTip =
    options?.fullscreenSupported && options.onToggleFullscreen
      ? h(
          "div",
          { class: "shortcut-fs-tip" },
          h(
            "span",
            { class: "muted small" },
            "On Windows, browsers intercept Alt+Tab outside Full Screen. Use Ctrl+Shift+P / Alt+K / Alt+Q anywhere, or enter Full Screen to lock OS keys.",
          ),
          h(
            "button",
            {
              class: "btn btn-sm",
              type: "button",
              onClick: () => options.onToggleFullscreen?.(),
            },
            "Toggle Full Screen",
          ),
        )
      : null;

  modal({
    title: "Keyboard shortcuts & custom keybindings",
    body: h(
      "div",
      {},
      fsTip,
      h(
        "section",
        { class: "shortcut-section" },
        h("div", { class: "shortcut-section-head" }, h("h4", { class: "shortcut-section-title" }, "Custom keybindings"), resetAllBtn),
        customList,
      ),
      ...sections,
    ),
    onClose: () => {
      stopCapture?.();
    },
  });
}

export function showAboutDialog(version: string, siteName: string): void {
  const mark = h("div", { class: "about-mark" });
  mark.appendChild(iconSvg("logo", 34));
  modal({
    title: "About",
    body: h(
      "div",
      { class: "about" },
      mark,
      h("div", { class: "about-name" }, siteName.trim() || "RAST"),
      h("div", { class: "about-version muted" }, version ? `Version ${version}` : "Version unavailable"),
      h(
        "p",
        { class: "about-copy muted" },
        "RAST — Resource Administration & Storage Toolkit. A self-hosted server administration workspace: files, users, containers, monitoring and backups in one desktop-like interface.",
      ),
      h("div", { class: "about-meta small faint" }, "Original interface design. No telemetry. All data stays on your server."),
    ),
  });
}
