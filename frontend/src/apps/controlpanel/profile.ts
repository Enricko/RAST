// Control Panel → Profile: identity, display name, password, appearance and
// active sessions.

import { apiErrorMessage } from "../../core/api";
import { badge, card, iconButton, usageBar } from "../../core/components";
import { h } from "../../core/dom";
import { formatBytes, formatDateTime, relativeTime } from "../../core/format";
import { formField, passwordField, validatePassword, validateRequiredText, withButtonBusy } from "../../core/forms";
import { iconSvg } from "../../core/icons";
import type { MeResponse, SessionInfo } from "../../core/types";
import { confirmDialog, errorMessage } from "../../core/ui";
import { debounceTask, getRealtime } from "../../core/realtime";
import { describeUserAgent, scrollToSection, type TabRenderContext } from "./common";

/** Each Control Panel profile page's "Revoke session" reopener (see below). */
const profileDialogs = new WeakMap<TabRenderContext, () => void>();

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
    h("p", { class: "cp-intro-detail muted" }, "Update how you appear on RAST, change your password and review where you are signed in. Wallpaper and theme live in the Appearance section."),
  );
  host.appendChild(intro);

  actions.appendChild(
    iconButton("refresh", "Refresh", () => {
      void reloadAll();
    }, { title: "Refresh profile" }),
  );

  // ---------------------------------------------------------------- identity
  // Identity and account details are redrawn when the account changes
  // (another window, another device, an administrator).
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

  // ---------------------------------------------------------------- sessions
  const sessionsCard = card({
    title: "Active sessions",
    subtitle: "Devices currently signed in to your account",
    actions: [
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
    h("div", { class: "cp-span-2" }, sessionsCard),
  );
  host.appendChild(grid);

  // -------------------------------------------------------------- behaviour
  /** `quiet`: a live refresh keeps the list in place while it loads, and
   * keeps it when loading fails. */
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
      // A name changed elsewhere fills the field unless it is being edited.
      if (displayInput.value === user.displayName && document.activeElement !== displayInput) {
        displayInput.value = fresh.user.displayName;
      }
      Object.assign(user, fresh.user);
      drawAccount(user);
    } catch {
      /* the tray is already refreshed by ctx.refreshUser */
    }
  }

  async function reloadAll(): Promise<void> {
    await Promise.all([reloadIdentity(), loadSessions()]);
  }

  // "Revoke session" opens again (a reload, another device) while that
  // session still exists; on the device it names, confirming signs that
  // device out, as asked. "Sign out other sessions" is not kept: on another
  // device it would mean the other sessions of that device.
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

  // Live: sessions signed in or out anywhere, and this account changed by
  // another window, another device or an administrator.
  const realtime = getRealtime(ctx.events);
  const refreshSessions = debounceTask(() => void loadSessions(true), 300);
  const refreshAccount = debounceTask(() => void reloadIdentity(), 300);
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

  await loadSessions();
  scrollToSection(host, tab.section);
  return () => {
    profileDialogs.get(tab)?.();
    profileDialogs.delete(tab);
    refreshSessions.cancel();
    refreshAccount.cancel();
    for (const stop of stops) stop();
  };
}

