// Control Panel → Alerts (administrators). The Rules tab: what is firing
// now, the rules (disk full, CPU or memory high for a while, a container
// stopped), and where alerts go besides the bell: email through RAST's Mail
// and a webhook. Ends with Reset / Apply; follows `alerts.changed` live.
// The other tabs come with RAST Pro (see alerts-pro.ts): chat channels, a
// live status card, uptime and history.

import { apiErrorMessage } from "../../core/api";
import { badge, banner } from "../../core/components";
import { h } from "../../core/dom";
import { formatDateTime, relativeTime } from "../../core/format";
import { getRealtime } from "../../core/realtime";
import type { TabRenderContext } from "./common";
import { lines } from "./alert-lists";
import { renderAlertsPro, type ProTab } from "./alerts-pro";
import { applyBar, checkOption, emptyList, hint, numberField, panelSection, tabStrip, toolButton, toolbar } from "./panel";

const ALERT_TABS: Array<{ id: "rules" | ProTab; label: string }> = [
  { id: "rules", label: "Rules" },
  { id: "channels", label: "Channels" },
  { id: "live", label: "Live status" },
  { id: "uptime", label: "Uptime" },
  { id: "history", label: "History" },
];

interface Threshold {
  enabled: boolean;
  percent: number;
  minutes: number;
}

export interface AlertSettings {
  enabled: boolean;
  cpu: Threshold;
  memory: Threshold;
  disk: Threshold;
  containers: { enabled: boolean; minutes: number; ignore: string[] };
  cooldownMinutes: number;
  notifyResolved: boolean;
  email: { enabled: boolean; to: string[] };
  webhook: { enabled: boolean; url: string };
}

interface Outcome {
  at: number;
  ok: boolean;
  detail: string;
}

interface ActiveAlert {
  key: string;
  title: string;
  severity: "warning" | "error" | "info" | "success";
  since: number;
  notified: boolean;
}

interface AlertsView {
  settings: AlertSettings;
  active: ActiveAlert[];
  delivery: { email: Outcome | null; webhook: Outcome | null };
  mail: { domain: string | null; sending: boolean; from: string | null };
  docker: boolean;
  tickSecs: number;
}

/** One "over N % for M minutes" rule: a check box, then its numbers. */
function thresholdRule(label: string, hintText: string, rule: Threshold, minMinutes: number, minutesLabel: string) {
  const on = checkOption({ label, hint: hintText });
  const percent = numberField({ label: "Alert at", value: rule.percent, min: 10, max: 99, unit: "% in use" });
  const minutes = numberField({ label: minutesLabel, value: rule.minutes, min: minMinutes, max: 1440, unit: "minutes" });
  return {
    el: h("div", {}, on.el, h("div", { class: "syn-indent" }, percent.el, minutes.el)),
    fill(next: Threshold) {
      on.input.checked = next.enabled;
      percent.input.value = String(next.percent);
      minutes.input.value = String(next.minutes);
    },
    read(): Threshold {
      return { enabled: on.input.checked, percent: percent.value(), minutes: minutes.value() };
    },
    sync(master: boolean) {
      on.input.disabled = !master;
      on.el.classList.toggle("is-disabled", !master);
      percent.setDisabled(!master || !on.input.checked);
      minutes.setDisabled(!master || !on.input.checked);
    },
  };
}


export async function renderAlertsTab(tab: TabRenderContext): Promise<() => void> {
  const { ctx, host, actions } = tab;
  host.replaceChildren();
  actions.replaceChildren();
  let current = ALERT_TABS.some((t) => t.id === tab.section) ? (tab.section as "rules" | ProTab) : "rules";
  const content = h("div", { class: "syn-body" });
  let stop: () => void = () => {};
  let shown = 0;
  const show = async (): Promise<void> => {
    stop();
    stop = () => {};
    const turn = ++shown;
    content.replaceChildren();
    if (current === "rules") {
      const next = await renderRules(tab, content);
      if (turn === shown) stop = next;
      else next();
    } else {
      stop = renderAlertsPro(tab, current, content);
    }
  };
  const strip = tabStrip(ALERT_TABS, current, (id) => {
    current = id as "rules" | ProTab;
    strip.set(id);
    ctx.saveState({ tab: "alerts", section: id });
    void show();
  });
  host.append(h("div", { class: "syn-page" }, strip.el, content));
  await show();
  return () => {
    shown += 1;
    stop();
  };
}

/** The Rules tab, free with RAST. */
async function renderRules(tab: TabRenderContext, content: HTMLElement): Promise<() => void> {
  const { ctx } = tab;
  let view = await ctx.api.get<AlertsView>("/api/alerts");
  const realtime = getRealtime(ctx.events);

  // ---- Now ----------------------------------------------------------------
  const activeBox = h("div", {});
  const drawActive = (): void => {
    if (!view.settings.enabled) {
      activeBox.replaceChildren(emptyList("Alerts are off."));
      return;
    }
    if (!view.active.length) {
      activeBox.replaceChildren(emptyList("Nothing is firing. Disks, CPU, memory and containers look normal."));
      return;
    }
    activeBox.replaceChildren(
      h(
        "div",
        { class: "syn-table-wrap" },
        h(
          "table",
          { class: "syn-table" },
          h("thead", {}, h("tr", {}, h("th", {}, "Alert"), h("th", {}, "Since"), h("th", {}, "Notified"))),
          h(
            "tbody",
            {},
            ...view.active.map((alert) =>
              h(
                "tr",
                {},
                h("td", {}, badge(alert.severity === "error" ? "Error" : "Warning", alert.severity === "error" ? "error" : "warn"), " ", alert.title),
                h("td", { class: "small", title: formatDateTime(alert.since) }, relativeTime(alert.since)),
                h("td", { class: "small" }, alert.notified ? "Yes" : "Held by the cooldown"),
              ),
            ),
          ),
        ),
      ),
    );
  };

  // ---- Rules --------------------------------------------------------------
  const master = checkOption({
    label: "Turn on alerts",
    hint: "Every administrator gets a notification here. Email and a webhook below are optional.",
  });
  const disk = thresholdRule("A disk fills up", "Each disk on its own. Read-only disks are left out.", view.settings.disk, 0, "Wait");
  const cpu = thresholdRule("CPU stays high", "The average over each check, so a short spike does not count.", view.settings.cpu, 1, "For at least");
  const memory = thresholdRule("Memory stays high", "Memory in use by programs (not the cache the system can free).", view.settings.memory, 1, "For at least");
  const containers = checkOption({
    label: "A Docker container stops",
    hint: "A container RAST has seen running that stopped, keeps restarting or reports itself unhealthy, also after a restart of the server. Containers it never saw running are left alone. Docker itself not answering is an alert too.",
  });
  const containerMinutes = numberField({ label: "Down for at least", value: view.settings.containers.minutes, min: 0, max: 1440, unit: "minutes" });
  const ignore = h("textarea", { class: "input syn-textarea", rows: 3, spellcheck: false, placeholder: "One name per line, e.g.\nnightly-backup" }) as HTMLTextAreaElement;
  const ignoreField = h("label", { class: "syn-field is-top" }, h("span", { class: "syn-field-label" }, "Never alert for"), h("span", { class: "syn-field-control" }, ignore));
  const dockerNote = h("div", {});
  const cooldown = numberField({ label: "Cooldown", value: view.settings.cooldownMinutes, min: 5, max: 10080, unit: "minutes" });
  const resolved = checkOption({ label: "Also tell me when an alert is over" });

  // ---- Email --------------------------------------------------------------
  const email = checkOption({ label: "Send alerts by email" });
  const recipients = h("textarea", { class: "input syn-textarea", rows: 3, spellcheck: false, placeholder: "One address per line, e.g.\nyou@example.com" }) as HTMLTextAreaElement;
  const recipientsField = h("label", { class: "syn-field is-top" }, h("span", { class: "syn-field-label" }, "Send to"), h("span", { class: "syn-field-control" }, recipients));
  const mailNote = h("div", {});
  const emailResult = h("div", {});

  // ---- Webhook ------------------------------------------------------------
  const webhook = checkOption({ label: "Post alerts to a webhook" });
  const webhookUrl = h("input", { class: "input", type: "url", spellcheck: false, autocomplete: "off", placeholder: "https://hooks.slack.com/services/…" }) as HTMLInputElement;
  const webhookField = h("label", { class: "syn-field" }, h("span", { class: "syn-field-label" }, "Address"), h("span", { class: "syn-field-control" }, webhookUrl));
  const webhookResult = h("div", {});

  const read = (): AlertSettings => ({
    enabled: master.input.checked,
    cpu: cpu.read(),
    memory: memory.read(),
    disk: disk.read(),
    containers: { enabled: containers.input.checked, minutes: containerMinutes.value(), ignore: lines(ignore.value) },
    cooldownMinutes: cooldown.value(),
    notifyResolved: resolved.input.checked,
    email: { enabled: email.input.checked, to: lines(recipients.value) },
    webhook: { enabled: webhook.input.checked, url: webhookUrl.value.trim() },
  });

  const testButton = toolButton("Send a test alert", () => void sendTest(), { icon: "bell" });
  let testing = false;
  const sync = (): void => {
    const on = master.input.checked;
    for (const rule of [disk, cpu, memory]) rule.sync(on);
    containers.input.disabled = !on;
    containers.el.classList.toggle("is-disabled", !on);
    containerMinutes.setDisabled(!on || !containers.input.checked);
    ignore.disabled = !on || !containers.input.checked;
    cooldown.setDisabled(!on);
    resolved.input.disabled = !on;
    email.input.disabled = !on;
    recipients.disabled = !on || !email.input.checked;
    webhook.input.disabled = !on;
    webhookUrl.disabled = !on || !webhook.input.checked;
    // A test with alerts off would not match what happens for real.
    testButton.disabled = !on || testing;
    testButton.title = on ? "" : "Turn on alerts to send a test.";
  };

  const outcomeLine = (outcome: Outcome | null): HTMLElement | string =>
    outcome
      ? hint(
          badge(outcome.ok ? "Sent" : "Failed", outcome.ok ? "ok" : "error"),
          " ",
          h("span", { title: formatDateTime(outcome.at) }, `Last tried ${relativeTime(outcome.at)}`),
          outcome.detail ? `: ${outcome.detail}` : "",
        )
      : "";

  const drawNotes = (): void => {
    dockerNote.replaceChildren(
      ...(view.docker ? [] : [hint("Docker integration is off in the server configuration, so containers are not watched.")]),
    );
    const mail = view.mail;
    const openMail = h("button", { class: "btn btn-sm", type: "button", onClick: () => tab.open?.("mail", "sending") }, "Open Mail settings");
    if (!email.input.checked) {
      mailNote.replaceChildren();
    } else if (!mail.domain) {
      mailNote.replaceChildren(
        banner({ kind: "warn", title: "Mail needs a domain first", message: "Alert emails go out through RAST's Mail. Set a mail domain and how mail is sent in Control Panel → Mail." }),
        openMail,
      );
    } else {
      mailNote.replaceChildren(
        hint(
          `Alert emails come from ${mail.from ?? "an administrator's address"}, the address of the administrator who last applied these settings.`,
          mail.sending ? "" : " Mail sends only to this server's own addresses until sending is set up in Control Panel → Mail.",
        ),
        ...(mail.sending ? [] : [openMail]),
      );
    }
    emptyOr(emailResult, outcomeLine(view.delivery.email));
    emptyOr(webhookResult, outcomeLine(view.delivery.webhook));
  };

  let baseline = "";
  const fill = (next: AlertsView): void => {
    view = next;
    const s = next.settings;
    master.input.checked = s.enabled;
    disk.fill(s.disk);
    cpu.fill(s.cpu);
    memory.fill(s.memory);
    containers.input.checked = s.containers.enabled;
    containerMinutes.input.value = String(s.containers.minutes);
    ignore.value = s.containers.ignore.join("\n");
    cooldown.input.value = String(s.cooldownMinutes);
    resolved.input.checked = s.notifyResolved;
    email.input.checked = s.email.enabled;
    recipients.value = s.email.to.join("\n");
    webhook.input.checked = s.webhook.enabled;
    webhookUrl.value = s.webhook.url;
    sync();
    baseline = JSON.stringify(read());
    bar.setDirty(false);
    drawActive();
    drawNotes();
  };

  const bar = applyBar({
    onReset: () => fill(view),
    onApply: async () => {
      try {
        fill(await ctx.api.put<AlertsView>("/api/alerts", read()));
        ctx.toast.success("Alerts saved");
      } catch (error) {
        ctx.toast.error(apiErrorMessage(error));
      }
    },
  });

  async function sendTest(): Promise<void> {
    testing = true;
    sync();
    try {
      const report = await ctx.api.post<{ email: Outcome | null; webhook: Outcome | null }>("/api/alerts/test", read());
      const failed = [report.email, report.webhook].filter((o): o is Outcome => Boolean(o && !o.ok));
      if (failed.length) {
        ctx.toast.error(failed.map((o) => o.detail).join(" · "));
      } else if (report.email || report.webhook) {
        ctx.toast.success(
          `Test alert sent${report.email ? " by email" : ""}${report.email && report.webhook ? " and" : ""}${report.webhook ? " to the webhook" : ""}. Check that it arrived.`,
        );
      } else {
        ctx.toast.success("Test alert sent to your notifications. Turn on email or a webhook to test those too.");
      }
    } catch (error) {
      ctx.toast.error(apiErrorMessage(error));
    } finally {
      testing = false;
      sync();
    }
  }

  const changed = (): void => {
    sync();
    drawNotes();
    bar.setDirty(JSON.stringify(read()) !== baseline);
  };

  const rulesSection = panelSection("Rules", [
    master.el,
    h(
      "div",
      { class: "syn-indent" },
      disk.el,
      cpu.el,
      memory.el,
      containers.el,
      h("div", { class: "syn-indent" }, containerMinutes.el, ignoreField),
      dockerNote,
    ),
  ]);
  const quietSection = panelSection("Messages", [
    cooldown.el,
    hint("Each alert sends one message when it starts. If it ends and comes back within the cooldown, it waits until the cooldown has passed."),
    resolved.el,
  ]);
  const emailSection = panelSection("Email", [email.el, h("div", { class: "syn-indent" }, recipientsField, mailNote), emailResult]);
  const webhookSection = panelSection("Webhook", [
    webhook.el,
    h(
      "div",
      { class: "syn-indent" },
      webhookField,
      hint("RAST posts JSON for each alert. Slack, Mattermost and Discord incoming webhooks show it as a message; other services get the fields one by one."),
    ),
    webhookResult,
  ]);
  for (const section of [rulesSection, quietSection, emailSection, webhookSection]) {
    section.addEventListener("input", changed);
    section.addEventListener("change", changed);
  }

  content.append(
    panelSection("Now", [activeBox], { aside: h("span", { class: "small muted" }, `checked every ${view.tickSecs} seconds`) }),
    rulesSection,
    quietSection,
    emailSection,
    webhookSection,
    toolbar(testButton, h("span", { class: "small muted" }, "Uses the settings on this page, saved or not.")),
    hint(
      "Discord, Telegram, WhatsApp, Slack, Teams, Google Chat and a live status card in your chat: the ",
      h("button", { class: "apro-inline-link", type: "button", onClick: () => tab.open?.("alerts", "channels") }, "Channels"),
      " tab, with RAST Pro.",
    ),
    h("div", { class: "syn-spacer" }),
    bar.el,
  );
  fill(view);

  const refresh = async (): Promise<void> => {
    try {
      const fresh = await ctx.api.get<AlertsView>("/api/alerts");
      if (JSON.stringify(read()) !== baseline) {
        // Keep unsaved edits; show the live parts only.
        view = { ...fresh, settings: view.settings };
        drawActive();
        drawNotes();
      } else {
        fill(fresh);
      }
    } catch {
      /* the page keeps what it shows; Reset or reopening loads it again */
    }
  };
  const unsubscribe = realtime.on("alerts.changed", () => void refresh());
  const unsubscribeMail = realtime.on("mail.admin", () => void refresh());
  const unsubscribeResync = realtime.onResync(() => void refresh());
  return () => {
    unsubscribe();
    unsubscribeMail();
    unsubscribeResync();
  };
}

function emptyOr(host: HTMLElement, content: HTMLElement | string): void {
  host.replaceChildren(...(typeof content === "string" ? [] : [content]));
}
