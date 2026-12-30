// Control Panel → Security → fail2ban: everything about fail2ban without the
// terminal. Install it with one click (a server component), turn it on or
// off, set how strict SSH protection is (failed sign-ins within minutes ban
// an address for minutes or for good, addresses never banned), see each
// jail with its banned addresses (Ban / Unban), and failed SSH sign-ins.
// Live: it follows the firewall report (liveReport) and install jobs.

import { sharedDialog } from "../../core/shared-dialog";
import { apiErrorMessage } from "../../core/api";
import { h } from "../../core/dom";
import { formatCount } from "../../core/format";
import { iconSvg } from "../../core/icons";
import { confirmDialog, modal } from "../../core/ui";
import { countTable, type Fail2banSettings, type FirewallReport, helperBanner, type Jail, liveReport, plural } from "./firewall";
import { installBox, jobTracker } from "./installer";
import { applyBar, checkOption, emptyList, expandRow, hint, numberField, panelSection, toolbar, toolButton, valueRow } from "./panel";
import type { PanelContext } from "./security";

const minutesText = (minutes: number): string => {
  if (minutes <= 0) return "for good";
  if (minutes % 1440 === 0) return plural(minutes / 1440, "day");
  if (minutes % 60 === 0) return plural(minutes / 60, "hour");
  return plural(minutes, "minute");
};

const secondsText = (seconds: number | null): string => (seconds === null ? "?" : seconds < 0 ? "for good" : minutesText(Math.max(1, Math.round(seconds / 60))));

export async function renderFail2banPanel(p: PanelContext): Promise<() => void> {
  const { ctx, host } = p;
  const opened = new Set<string>(["sshd"]);

  // ---- General + SSH protection: one form with Reset / Apply ----------------------
  const statusBox = h("div", {});
  const enable = checkOption({ label: "Enable fail2ban", hint: "Runs now and whenever the server starts." });
  const ssh = checkOption({ label: "Protect SSH sign-ins", hint: "Watch the SSH server's log (jail sshd)." });
  const retries = numberField({ label: "Failed sign-ins", value: 5, min: 1, max: 100 });
  const within = numberField({ label: "Within", value: 10, min: 1, max: 10080, unit: "minutes" });
  const expire = checkOption({ label: "Enable ban expiration" });
  const banFor = numberField({ label: "Unban after", value: 10, min: 1, max: 525600, unit: "minutes" });
  const ignore = h("textarea", { class: "input syn-textarea", rows: 4, spellcheck: false, placeholder: "One per line, e.g.\n192.168.1.0/24\n203.0.113.7" }) as HTMLTextAreaElement;
  const ignoreField = h(
    "label",
    { class: "syn-field is-top" },
    h("span", { class: "syn-field-label" }, "Never ban"),
    h("span", { class: "syn-field-control" }, ignore),
  );
  const settingsBox = h(
    "div",
    {},
    ssh.el,
    h("div", { class: "syn-indent" }, retries.el, within.el, expire.el, h("div", { class: "syn-indent" }, banFor.el)),
    ignoreField,
    hint("Addresses and networks here are never banned, for example your home or office network. This machine (127.0.0.1, ::1) never is."),
  );
  const generalSection = panelSection("General", [statusBox]);
  const settingsSection = panelSection("SSH Protection", [settingsBox]);
  const jailsBox = h("div", {});
  const sshBox = h("div", {});
  const jailsSection = panelSection("Jails", [jailsBox]);
  const sshSection = panelSection("SSH Sign-ins", [sshBox], { aside: h("span", { class: "small muted" }, "last 24 hours") });

  interface Form {
    enabled: boolean;
    settings: Fail2banSettings;
  }
  let baseline = "";
  const read = (): Form => ({
    enabled: enable.input.checked,
    settings: {
      ssh: ssh.input.checked,
      maxRetry: retries.value(),
      findMinutes: within.value(),
      banMinutes: expire.input.checked ? banFor.value() : 0,
      ignore: ignore.value
        .split(/[\s,]+/)
        .map((line) => line.trim())
        .filter(Boolean),
    },
  });
  const sync = (): void => {
    const on = ssh.input.checked;
    retries.setDisabled(!on);
    within.setDisabled(!on);
    expire.input.disabled = !on;
    expire.el.classList.toggle("is-disabled", !on);
    banFor.setDisabled(!on || !expire.input.checked);
  };
  const fill = (v: FirewallReport): void => {
    const f = v.fail2ban;
    enable.input.checked = f.running || f.enabled === true;
    ssh.input.checked = f.settings.ssh;
    retries.input.value = String(f.settings.maxRetry);
    within.input.value = String(f.settings.findMinutes);
    expire.input.checked = f.settings.banMinutes > 0;
    if (f.settings.banMinutes > 0) banFor.input.value = String(f.settings.banMinutes);
    ignore.value = f.settings.ignore.join("\n");
    sync();
    baseline = JSON.stringify(read());
    bar.setDirty(false);
  };
  const dirty = (): boolean => JSON.stringify(read()) !== baseline;
  const bar = applyBar({
    onReset: () => fill(report.get()),
    onApply: async () => {
      const want = read();
      const before = JSON.parse(baseline) as Form;
      try {
        if (want.enabled !== before.enabled && !want.enabled) {
          const ok = await confirmDialog({
            title: "Turn fail2ban off",
            message: "Addresses that keep failing to sign in are no longer banned, and the bans now in place are lifted.",
            confirmLabel: "Turn off",
            danger: true,
            within: ctx.root,
          });
          if (!ok) return;
        }
        if (JSON.stringify(want.settings) !== JSON.stringify(before.settings)) {
          report.set(await ctx.api.put<FirewallReport>("/api/security/fail2ban/settings", want.settings));
        }
        if (want.enabled !== before.enabled) {
          report.set(await ctx.api.post<FirewallReport>("/api/security/fail2ban/service", { enabled: want.enabled }));
        }
        fill(report.get());
      } catch (error) {
        ctx.toast.error(apiErrorMessage(error));
      }
    },
  });
  const onChange = (): void => {
    sync();
    bar.setDirty(dirty());
  };
  for (const section of [generalSection, settingsSection]) {
    section.addEventListener("input", onChange);
    section.addEventListener("change", onChange);
  }

  host.append(generalSection, settingsSection, jailsSection, sshSection, h("div", { class: "syn-spacer" }), bar.el);

  // ---- Drawing -------------------------------------------------------------------------
  function drawGeneral(v: FirewallReport): void {
    const f = v.fail2ban;
    if (!v.helper) {
      statusBox.replaceChildren(helperBanner(v));
      return;
    }
    if (!f.installed) {
      statusBox.replaceChildren(
        valueRow("Status", h("span", { class: "syn-status" }, h("span", { class: "syn-dot" }), v.installing?.fail2ban ? "Installing" : "Not installed")),
        hint("fail2ban watches the server's sign-in logs and bans an address at the firewall after too many failed sign-ins. It protects SSH from the start; the settings below appear once it is installed."),
        installBox(p, jobs, {
          component: "fail2ban",
          label: "Install fail2ban",
          jobId: v.installing?.fail2ban ?? null,
          note: "From Ubuntu's own packages, in about a minute.",
          onStarted: () => void report.reload(),
        }),
      );
      return;
    }
    const banned = f.jails.reduce((sum, jail) => sum + jail.currentlyBanned, 0);
    const status = f.running
      ? h("span", { class: "syn-status" }, h("span", { class: "syn-dot is-ok" }), `Running · ${plural(f.jails.length, "jail")} · ${formatCount(banned)} banned now`)
      : h("span", { class: "syn-status" }, h("span", { class: "syn-dot is-warn" }), f.enabled === false ? "Off" : "Stopped");
    statusBox.replaceChildren(valueRow("Status", status), enable.el);
  }

  function drawJails(v: FirewallReport): void {
    const f = v.fail2ban;
    if (!f.installed || !v.helper) {
      jailsBox.replaceChildren(hint(v.helper ? "Jails appear once fail2ban is installed." : "Shown once the root helper runs."));
      return;
    }
    if (!f.running) {
      jailsBox.replaceChildren(emptyList("fail2ban is off, so no jail watches right now."));
      return;
    }
    jailsBox.replaceChildren(
      f.jails.length
        ? h("div", { class: "syn-list", role: "list" }, ...f.jails.map((jail) => jailRow(jail)))
        : emptyList("No jail is on. Protect SSH sign-ins (above) turns on the sshd jail."),
    );
  }

  function jailRow(jail: Jail): HTMLElement {
    const mark = jail.currentlyBanned ? "warn" : "ok";
    const rule =
      jail.maxretry !== null
        ? `Bans ${jail.bantime !== null && jail.bantime < 0 ? "for good" : `for ${secondsText(jail.bantime)}`} after ${plural(jail.maxretry, "failure")} within ${secondsText(jail.findtime)}`
        : "";
    return expandRow({
      icon: h("span", {}, iconSvg("shieldAlert", 24), h("span", { class: `syn-item-badge is-${mark}` }, iconSvg(mark === "ok" ? "check" : "warning", 10))),
      title: [jail.name === "sshd" ? "sshd (SSH)" : jail.name, h("span", { class: `syn-date is-${mark}` }, ` - ${formatCount(jail.currentlyBanned)} banned`)],
      subtitle: [[rule, `${formatCount(jail.currentlyFailed)} failing now`, `${formatCount(jail.totalBanned)} banned in total`].filter(Boolean).join(" · ")],
      open: opened.has(jail.name),
      onToggle: (open) => {
        if (open) opened.add(jail.name);
        else opened.delete(jail.name);
      },
      detail: () =>
        h(
          "div",
          { class: "net-detail" },
          toolbar(toolButton("Ban an address", () => openBan(jail.name), { icon: "plus" })),
          jail.banned.length
            ? h(
                "div",
                { class: "syn-table-wrap" },
                h(
                  "table",
                  { class: "syn-table" },
                  h("thead", {}, h("tr", {}, h("th", {}, "Banned address"), h("th", {}, ""))),
                  h(
                    "tbody",
                    {},
                    ...jail.banned.map((ip) =>
                      h(
                        "tr",
                        {},
                        h("td", {}, h("code", {}, ip)),
                        h("td", { class: "syn-cell-end" }, h("button", { class: "btn btn-sm btn-ghost", type: "button", onClick: () => void unban(jail.name, ip) }, "Unban")),
                      ),
                    ),
                  ),
                ),
              )
            : emptyList("Nobody is banned right now."),
          jail.bannedMore ? hint(`${plural(jail.bannedMore, "more address", "more addresses")} banned besides these.`) : null,
          hint(`${formatCount(jail.totalFailed)} failed sign-ins seen since fail2ban started.`),
        ),
    });
  }

  function drawSsh(v: FirewallReport): void {
    if (!v.helper) {
      sshBox.replaceChildren(hint("Shown once the root helper runs."));
      return;
    }
    const s = v.ssh;
    if (!s) {
      sshBox.replaceChildren(hint("The system journal is not available here, so SSH sign-ins are not counted."));
      return;
    }
    sshBox.replaceChildren(
      ...[
        h("div", { class: "sec-big" }, h("strong", {}, formatCount(s.total)), h("span", { class: "muted" }, s.total === 1 ? " failed SSH sign-in" : " failed SSH sign-ins")),
        s.sources.length ? countTable("Top sources", s.sources, "Nobody tried") : null,
        hint(v.fail2ban.running ? "fail2ban bans the addresses that keep failing." : "Once fail2ban runs, it bans the addresses that keep failing."),
      ].filter((node): node is HTMLElement => node !== null),
    );
  }

  function draw(v: FirewallReport): void {
    drawGeneral(v);
    settingsSection.hidden = !v.fail2ban.installed || !v.helper;
    drawJails(v);
    drawSsh(v);
    if (!dirty()) fill(v);
    bar.el.hidden = !v.fail2ban.installed || !v.helper;
  }

  // ---- Ban / unban --------------------------------------------------------------------------
  async function unban(jail: string, ip: string): Promise<void> {
    const ok = await confirmDialog({
      title: `Unban ${ip}`,
      message: `${ip} may connect again. fail2ban bans it again if it keeps failing to sign in.`,
      confirmLabel: "Unban",
      within: ctx.root,
    });
    if (!ok) return;
    try {
      report.set(await ctx.api.post<FirewallReport>("/api/security/fail2ban/unban", { jail, ip }));
    } catch (error) {
      ctx.toast.error(apiErrorMessage(error));
    }
  }

  const openBan = sharedDialog(ctx, "jail-ban", banDialog, (jail) => ({ jail }), ({ jail }) => (typeof jail === "string" ? jail : undefined));

  function banDialog(jail: string): void {
    const value = h("input", { class: "input", type: "text", placeholder: "203.0.113.7", autocomplete: "off" }) as HTMLInputElement;
    const error = h("p", { class: "small sec-warn", role: "alert" });
    modal({
      title: `Ban an address (${jail})`,
      within: ctx.root,
      body: h(
        "div",
        { class: "sec-dialog" },
        h("label", { class: "syn-field" }, h("span", { class: "syn-field-label" }, "IP address"), h("span", { class: "syn-field-control" }, value)),
        hint("Banned at the firewall for the jail's ban time."),
        error,
      ),
      actions: [
        { label: "Cancel", variant: "ghost", onClick: (close) => close() },
        {
          label: "Ban",
          variant: "primary",
          keepOpen: true,
          onClick: async (close) => {
            error.textContent = "";
            try {
              report.set(await ctx.api.post<FirewallReport>("/api/security/fail2ban/ban", { jail, ip: value.value.trim() }));
              close();
            } catch (err) {
              error.textContent = apiErrorMessage(err);
            }
          },
        },
      ],
    });
    window.setTimeout(() => value.focus(), 50);
  }

  const jobs = jobTracker(p, () => void report.reload(true));
  const report = await liveReport(p, draw);
  fill(report.get());
  return () => {
    report.stop();
    jobs.stop();
  };
}
