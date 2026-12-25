// Control Panel → Settings: server-wide preferences (editable) and read-only
// configuration that comes from the server config file/environment.

import { apiErrorMessage } from "../../core/api";
import { banner } from "../../core/components";
import { getRealtime } from "../../core/realtime";
import { h } from "../../core/dom";
import {
  formField,
  gibText,
  gibToBytes,
  parseGib,
  validateGib,
  validateRequiredText,
  withButtonBusy,
} from "../../core/forms";
import { formatBytes } from "../../core/format";
import { iconSvg } from "../../core/icons";
import type { Settings } from "../../core/types";
import { scrollToSection, type TabRenderContext } from "./common";
import { emptyList, hint, panelSection, tabStrip, valueRow } from "./panel";
import { renderAppResources } from "./app-resources";

const SETTINGS_TABS = [
  { id: "preferences", label: "Preferences" },
  { id: "resources", label: "App resources" },
  { id: "configuration", label: "Server configuration" },
];

const READ_ONLY_LABELS: Record<string, string> = {
  bind: "Listen address",
  publicUrl: "Public URL",
  dataDir: "Data directory",
  storageDir: "Storage directory",
  sessionTtlHours: "Session lifetime",
  monitorIntervalSecs: "Monitor interval",
  maxUploadBytes: "Maximum upload size",
  dockerEnabled: "Docker integration",
  secureCookies: "Secure cookies",
  registrationEnabled: "Public registration",
};

function formatConfigValue(key: string, value: unknown): string {
  if (typeof value === "boolean") return value ? "Enabled" : "Disabled";
  if (key === "maxUploadBytes" && typeof value === "number") return formatBytes(value);
  if (key === "sessionTtlHours" && typeof value === "number") return `${value} hours`;
  if (key === "monitorIntervalSecs" && typeof value === "number") return `${value} seconds`;
  if (value === null || value === undefined || value === "") return "not configured";
  return String(value);
}

export async function renderSettingsTab(tab: TabRenderContext): Promise<() => void> {
  const { ctx, host, actions } = tab;
  let settings = await ctx.api.get<Settings>("/api/settings");
  host.replaceChildren();
  actions.replaceChildren();
  const realtime = getRealtime(ctx.events);
  let saving = false;


  // ------------------------------------------------------------ editable form
  const siteName = h("input", { class: "input", type: "text", value: settings.siteName, autocomplete: "off" });
  const siteNameField = formField({
    label: "Site name",
    control: siteName,
    required: true,
    hint: "Shown in the browser title, start menu and about dialog. 1–64 characters.",
  });
  const loginMessage = h("textarea", { class: "textarea", rows: 2, value: settings.loginMessage, placeholder: "Optional short announcement for users" });
  const loginMessageField = formField({
    label: "Login message",
    control: loginMessage,
    hint: "Stored in server settings (max 200 characters).",
  });
  const auditDays = h("input", {
    class: "input",
    type: "number",
    min: "1",
    max: "3650",
    step: "1",
    value: String(settings.auditRetentionDays),
  });
  const auditField = formField({
    label: "Activity log retention (days)",
    control: auditDays,
    required: true,
    hint: "Older audit entries are pruned automatically. 1–3650 days.",
  });
  const trashDays = h("input", {
    class: "input",
    type: "number",
    min: "1",
    max: "3650",
    step: "1",
    value: String(settings.trashRetentionDays),
  });
  const trashField = formField({
    label: "Recycle bin retention (days)",
    control: trashDays,
    required: true,
    hint: "Deleted files are purged from the recycle bin after this period.",
  });
  const defaultQuota = h("input", {
    class: "input",
    type: "number",
    min: "0",
    step: "any",
    value: gibText(settings.defaultQuotaBytes),
  });
  const defaultQuotaField = formField({
    label: "Default quota for new users (GiB)",
    control: defaultQuota,
    hint: "0 means unlimited.",
  });
  // 2FA enforcement lives in Security → Account now; this row points there.
  const TWO_FACTOR_LABEL: Record<string, string> = {
    off: "Optional (users choose in Profile)",
    admins: "Required for administrators",
    all: "Required for all accounts",
  };
  const twoFactorValue = h("span", {}, TWO_FACTOR_LABEL[settings.requireTwoFactor ?? "off"] ?? "Optional");
  const requireTwoFactorField = {
    el: h(
      "div",
      { class: "field" },
      h("span", { class: "field-label" }, "Two-factor authentication (2FA)"),
      h(
        "div",
        { class: "row wrap" },
        twoFactorValue,
        h("button", { class: "btn btn-sm", type: "button", onClick: () => tab.open?.("security", "account") }, "Change in Security → Account"),
      ),
    ),
  };
  const alert = h("div", { class: "banner banner-error", hidden: true, role: "alert" });
  const savedNote = h("span", { class: "saved-note small", ariaLive: "polite" });
  const saveButton = h("button", { class: "btn btn-primary", type: "button" }, iconSvg("check", 16), "Save settings");
  const resetButton = h("button", { class: "btn btn-ghost", type: "button" }, "Reset changes");
  let snapshot = {
    siteName: settings.siteName,
    loginMessage: settings.loginMessage,
    auditRetentionDays: settings.auditRetentionDays,
    trashRetentionDays: settings.trashRetentionDays,
    defaultQuotaBytes: settings.defaultQuotaBytes,
  };
  // The box shows a rounded number: left alone, the quota stays as it is.
  const quotaBytes = (): number =>
    defaultQuota.value === gibText(snapshot.defaultQuotaBytes) ? snapshot.defaultQuotaBytes : gibToBytes(parseGib(defaultQuota.value));
  const isDirty = (): boolean =>
    siteName.value.trim() !== snapshot.siteName ||
    loginMessage.value.trim() !== snapshot.loginMessage ||
    Number(auditDays.value) !== snapshot.auditRetentionDays ||
    Number(trashDays.value) !== snapshot.trashRetentionDays ||
    quotaBytes() !== snapshot.defaultQuotaBytes;
  const refreshDirty = (): void => {
    saveButton.disabled = !isDirty();
    resetButton.disabled = !isDirty();
  };
  [siteName, loginMessage, auditDays, trashDays, defaultQuota].forEach((input) => {
    input.addEventListener("input", refreshDirty);
    input.addEventListener("change", refreshDirty);
  });
  refreshDirty();

  resetButton.addEventListener("click", () => {
    siteName.value = snapshot.siteName;
    loginMessage.value = snapshot.loginMessage;
    auditDays.value = String(snapshot.auditRetentionDays);
    trashDays.value = String(snapshot.trashRetentionDays);
    defaultQuota.value = gibText(snapshot.defaultQuotaBytes);
    alert.hidden = true;
    refreshDirty();
  });

  saveButton.addEventListener("click", () => {
    alert.hidden = true;
    siteNameField.setError(null);
    loginMessageField.setError(null);
    auditField.setError(null);
    trashField.setError(null);
    defaultQuotaField.setError(null);
    let invalid = false;
    const siteNameError = validateRequiredText(siteName.value, "Site name", 64);
    if (siteNameError) {
      siteNameField.setError(siteNameError);
      invalid = true;
    }
    if ([...loginMessage.value].length > 200) {
      loginMessageField.setError("Login message must be at most 200 characters");
      invalid = true;
    }
    const auditValue = Number(auditDays.value);
    if (!Number.isInteger(auditValue) || auditValue < 1 || auditValue > 3650) {
      auditField.setError("Enter a whole number between 1 and 3650");
      invalid = true;
    }
    const trashValue = Number(trashDays.value);
    if (!Number.isInteger(trashValue) || trashValue < 1 || trashValue > 3650) {
      trashField.setError("Enter a whole number between 1 and 3650");
      invalid = true;
    }
    const quotaError = validateGib(defaultQuota.value, { allowZero: true });
    if (quotaError) {
      defaultQuotaField.setError(quotaError);
      invalid = true;
    }
    if (invalid) return;
    saving = true;
    void withButtonBusy(saveButton, "Saving…", async () => {
      try {
        const updated = await ctx.api.patch<Settings>("/api/settings", {
          siteName: siteName.value.trim(),
          loginMessage: loginMessage.value.trim(),
          auditRetentionDays: auditValue,
          trashRetentionDays: trashValue,
          defaultQuotaBytes: quotaBytes(),
        });
        snapshot = {
          siteName: updated.siteName,
          loginMessage: updated.loginMessage,
          auditRetentionDays: updated.auditRetentionDays,
          trashRetentionDays: updated.trashRetentionDays,
          defaultQuotaBytes: updated.defaultQuotaBytes,
        };
        ctx.store.patch({ siteName: updated.siteName, loginMessage: updated.loginMessage });
        savedNote.textContent = "Saved";
        window.setTimeout(() => {
          savedNote.textContent = "";
        }, 2400);
        ctx.toast.success("Server settings saved");
      } catch (error) {
        alert.hidden = false;
        alert.textContent = apiErrorMessage(error);
      } finally {
        saving = false;
      }
      // Last, as the button gets its own state back only now.
    }).finally(refreshDirty);
  });

  const conflictHost = h("div", { class: "cp-conflict", hidden: true });

  /** Replace the form baseline with the latest server copy. */
  function adoptServerSettings(fresh: Settings): void {
    settings = fresh;
    snapshot = {
      siteName: fresh.siteName,
      loginMessage: fresh.loginMessage,
      auditRetentionDays: fresh.auditRetentionDays,
      trashRetentionDays: fresh.trashRetentionDays,
      defaultQuotaBytes: fresh.defaultQuotaBytes,
    };
    siteName.value = fresh.siteName;
    loginMessage.value = fresh.loginMessage;
    auditDays.value = String(fresh.auditRetentionDays);
    trashDays.value = String(fresh.trashRetentionDays);
    defaultQuota.value = gibText(fresh.defaultQuotaBytes);
    twoFactorValue.textContent = TWO_FACTOR_LABEL[fresh.requireTwoFactor ?? "off"] ?? "Optional";
    ctx.store.patch({ siteName: fresh.siteName, loginMessage: fresh.loginMessage });
    conflictHost.hidden = true;
    alert.hidden = true;
    refreshDirty();
  }

  function showConflict(): void {
    conflictHost.hidden = false;
    conflictHost.replaceChildren(
      h(
        "div",
        { class: "banner banner-warn", role: "status" },
        h("span", { class: "banner-icon" }, iconSvg("warning", 16)),
        h(
          "div",
          { class: "banner-body" },
          h("div", { class: "banner-title" }, "Server settings changed in another session"),
          h(
            "div",
            { class: "banner-message" },
            "Your unsaved edits were kept. Reload to review the latest saved values, or save to overwrite them.",
          ),
          h(
            "button",
            { class: "btn btn-sm", type: "button", onClick: () => void reloadFromServer() },
            "Reload",
          ),
        ),
      ),
    );
  }

  async function reloadFromServer(): Promise<void> {
    try {
      const fresh = await ctx.api.get<Settings>("/api/settings");
      adoptServerSettings(fresh);
      ctx.toast.success("Settings reloaded from the server");
    } catch (error) {
      ctx.toast.error(apiErrorMessage(error));
    }
  }

  const formCard = panelSection("Preferences", [
    hint("Preferences stored in the RAST database. Changes apply immediately to all users."),
    conflictHost,
    siteNameField.el,
    loginMessageField.el,
    h("div", { class: "form-grid-2" }, auditField.el, trashField.el),
    defaultQuotaField.el,
    requireTwoFactorField.el,
    alert,
    h("div", { class: "row wrap form-actions" }, saveButton, resetButton, savedNote),
  ]);

  // ---------------------------------------------------------------- read-only
  const readOnlyKeys = Array.isArray(settings.config.readOnly) ? settings.config.readOnly : [];
  const configEntries = Object.entries(settings.config).filter(([key]) => key !== "readOnly");
  const readOnlyRows: HTMLElement[] = configEntries.map(([key, value]) =>
    valueRow(
      READ_ONLY_LABELS[key] ?? key,
      h("span", {}, formatConfigValue(key, value), readOnlyKeys.includes(key) ? h("span", { class: "small muted" }, " · controlled by server configuration") : null),
    ),
  );
  const readOnlyCard = panelSection("Server configuration", [
    banner({
      kind: "info",
      message: "These values can only be changed by editing the server configuration and restarting RAST. They are shown here for reference.",
    }),
    ...(readOnlyRows.length ? readOnlyRows : [emptyList("No server configuration was returned.")]),
    hint("Fields managed by the server configuration file are read-only here."),
  ]);

  let disposed = false;
  let resources: Awaited<ReturnType<typeof renderAppResources>> | null = null;
  const showSection = (id: string): void => {
    if (id !== "resources") {
      body.replaceChildren(id === "configuration" ? readOnlyCard : formCard);
      return;
    }
    if (resources) {
      body.replaceChildren(resources.el);
      return;
    }
    body.replaceChildren(h("p", { class: "muted" }, "Loading…"));
    void renderAppResources(tab)
      .then((page) => {
        resources = page;
        if (!disposed && current === "resources") body.replaceChildren(page.el);
      })
      .catch((error: unknown) => {
        if (!disposed && current === "resources") body.replaceChildren(banner({ kind: "error", message: apiErrorMessage(error) }));
      });
  };

  let current = "preferences";
  const body = h("div", { class: "syn-body" }, formCard);
  const strip = tabStrip(SETTINGS_TABS, current, (id) => {
    current = id;
    strip.set(id);
    ctx.saveState({ tab: "settings", section: id });
    showSection(id);
  });
  // "vscode": its name while VS Code was the only app it held.
  const section = tab.section === "vscode" ? "resources" : tab.section;
  if (section === "configuration" || section === "resources") {
    current = section;
    strip.set(current);
    showSection(current);
  }
  host.append(h("div", { class: "syn-page" }, strip.el, body));
  scrollToSection(host, tab.section);

  const unsubscribe = realtime.on<{ keys?: string[] }>("settings.changed", (data) => {
    if (saving) return;
    const keys = Array.isArray(data?.keys) ? data.keys : [];
    if (keys.includes("appResources")) void resources?.refresh().catch(() => undefined);
    const relevant = ["siteName", "loginMessage", "auditRetentionDays", "trashRetentionDays", "defaultQuotaBytes", "requireTwoFactor"];
    if (keys.length > 0 && !keys.some((key) => relevant.includes(key))) return;
    void (async () => {
      try {
        const fresh = await ctx.api.get<Settings>("/api/settings");
        if (saving) return;
        if (isDirty()) showConflict();
        else adoptServerSettings(fresh);
      } catch {
        /* the tab keeps its current values; a manual reload is still possible */
      }
    })();
  });
  const unsubscribeResync = realtime.onResync(() => {
    if (!isDirty()) void reloadFromServer();
    void resources?.refresh().catch(() => undefined);
  });
  return () => {
    disposed = true;
    unsubscribe();
    unsubscribeResync();
  };
}
