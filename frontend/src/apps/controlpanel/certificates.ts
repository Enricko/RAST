// Control Panel → Security → Certificate: the SSL certificates of this
// server's domains (found in RAST's address and the tunnel / web server
// configuration, or added here), each with its expiry date; the chevron opens
// its details in place. RAST checks them every 6 hours and notifies
// administrators before one expires; Action → Check now checks at once.
// Live through `security.changed` (part "certificates").

import { sharedDialog } from "../../core/shared-dialog";
import { apiErrorMessage } from "../../core/api";
import { badge, banner, kvList, type Tone } from "../../core/components";
import { h } from "../../core/dom";
import { formatCount, formatDate, formatDateTime, relativeTime } from "../../core/format";
import { iconSvg } from "../../core/icons";
import { debounceTask, getRealtime } from "../../core/realtime";
import { confirmDialog, contextMenu, modal } from "../../core/ui";
import { emptyList, expandRow, hint, toolbar, toolButton } from "./panel";
import type { PanelContext } from "./security";

type Status = "ok" | "warning" | "critical" | "expired" | "untrusted" | "error" | "pending";

interface CertResult {
  checkedAt: number;
  address: string | null;
  error: string | null;
  trusted: boolean;
  trustError: string | null;
  subject: string | null;
  issuer: string | null;
  notBefore: number | null;
  notAfter: number | null;
  names: string[];
  namesMore: number;
  serial: string | null;
  fingerprint: string | null;
  protocol: string | null;
}

interface CertItem {
  key: string;
  host: string;
  port: number;
  sources: string[];
  custom: boolean;
  hidden: boolean;
  status: Status;
  daysLeft: number | null;
  result: CertResult | null;
}

interface CertView {
  warnDays: number;
  criticalDays: number;
  checkedAt: number | null;
  nextCheckAt: number | null;
  checking: boolean;
  items: CertItem[];
  hidden: CertItem[];
}

const STATUS_LABEL: Record<Status, string> = {
  ok: "Valid",
  warning: "Expires soon",
  critical: "Expires very soon",
  expired: "Expired",
  untrusted: "Not trusted",
  error: "Check failed",
  pending: "Not checked yet",
};

const STATUS_TONE: Record<Status, Tone> = {
  ok: "ok",
  warning: "warn",
  critical: "error",
  expired: "error",
  untrusted: "warn",
  error: "error",
  pending: "neutral",
};

/** The colour of a row's date and lock badge. */
const STATUS_MARK: Record<Status, "ok" | "warn" | "error" | "off"> = {
  ok: "ok",
  warning: "warn",
  critical: "error",
  expired: "error",
  untrusted: "warn",
  error: "error",
  pending: "off",
};

const plural = (n: number, one: string, many = `${one}s`): string => `${formatCount(n)} ${n === 1 ? one : many}`;
const nameOf = (item: CertItem): string => (item.port === 443 ? item.host : `${item.host}:${item.port}`);
const bodyOf = (item: CertItem) => ({ host: item.host, port: item.port });

/** "in 6 h" / "in 25 min" / "soon" for a time ahead. */
function untilText(ts: number | null): string {
  if (!ts) return "soon";
  const minutes = Math.round((ts - Date.now()) / 60_000);
  if (minutes < 1) return "soon";
  if (minutes < 60) return `in ${minutes} min`;
  return `in ${Math.round(minutes / 60)} h`;
}

function daysText(item: CertItem): string {
  const days = item.daysLeft;
  if (days === null) return STATUS_LABEL[item.status];
  if (days < 0) return days === -1 ? "Expired yesterday" : `Expired ${formatCount(-days)} days ago`;
  if (days === 0) return "Expires today";
  if (days === 1) return "1 day left";
  return `${formatCount(days)} days left`;
}

export async function renderCertificatePanel(p: PanelContext): Promise<() => void> {
  const { ctx, host, actions } = p;
  let view = await ctx.api.get<CertView>("/api/security/certificates");
  let disposed = false;
  let selected: string | null = null;
  const opened = new Set<string>();

  const status = h("span", { class: "small muted" });
  actions.replaceChildren(status);
  const listHost = h("div", {});
  const actionButton = toolButton("Action", () => openActions());
  actionButton.append(iconSvg("chevronDown", 12));
  host.append(
    toolbar(
      toolButton("Add", () => openAdd(), { primary: true }),
      actionButton,
      toolButton("Settings", () => openSettings()),
    ),
    listHost,
  );

  async function load(): Promise<void> {
    try {
      const next = await ctx.api.get<CertView>("/api/security/certificates");
      if (!disposed) {
        view = next;
        render();
      }
    } catch {
      /* the list keeps its last state */
    }
  }

  async function call(run: () => Promise<CertView>, done?: string): Promise<boolean> {
    try {
      view = await run();
      render();
      if (done) ctx.toast.success(done);
      return true;
    } catch (error) {
      ctx.toast.error(apiErrorMessage(error));
      return false;
    }
  }

  const find = (key: string | null): CertItem | undefined =>
    key ? view.items.find((item) => item.key === key) ?? view.hidden.find((item) => item.key === key) : undefined;

  // ---- Actions ----------------------------------------------------------------

  function openActions(): void {
    const item = find(selected);
    const rect = actionButton.getBoundingClientRect();
    contextMenu(
      rect.left,
      rect.bottom,
      [
        { label: view.checking ? "Checking…" : "Check all now", icon: "refresh", disabled: view.checking, onClick: () => void call(() => ctx.api.post<CertView>("/api/security/certificates/check", {})) },
        { label: item ? `Check ${nameOf(item)} again` : "Check selected again", icon: "check", disabled: !item || item.hidden, onClick: () => item && void checkOne(item) },
        "separator",
        {
          label: item ? (item.custom ? `Remove ${nameOf(item)}` : `Hide ${nameOf(item)}`) : "Hide or remove selected",
          icon: "eyeOff",
          disabled: !item || item.hidden,
          onClick: () => item && void hideOrRemove(item),
        },
      ],
      { ariaLabel: "Certificate actions", anchor: actionButton },
    );
  }

  async function checkOne(item: CertItem): Promise<void> {
    await call(() => ctx.api.post<CertView>("/api/security/certificates/check", bodyOf(item)), `${nameOf(item)} checked.`);
  }

  async function hideOrRemove(item: CertItem): Promise<void> {
    const ok = await confirmDialog({
      title: item.custom ? `Remove ${nameOf(item)}` : `Hide ${nameOf(item)}`,
      message: item.custom ? "RAST stops checking it." : "RAST stops checking it. It stays under Hidden domains, where Show again brings it back.",
      confirmLabel: item.custom ? "Remove" : "Hide",
      within: ctx.root,
    });
    if (ok) await call(() => ctx.api.post<CertView>("/api/security/certificates/remove", bodyOf(item)), item.custom ? "Removed." : "Hidden.");
  }

  const openAdd = sharedDialog(ctx, "certificate-add", addDialog);
  const openSettings = sharedDialog(ctx, "certificate-settings", settingsDialog);

  function addDialog(): void {
    const address = h("input", { class: "input", type: "text", placeholder: "shop.example.com", spellcheck: false, autocomplete: "off" }) as HTMLInputElement;
    const port = h("input", { class: "input syn-number", type: "number", min: "1", max: "65535", placeholder: "443" }) as HTMLInputElement;
    const field = (label: string, control: HTMLElement): HTMLElement =>
      h("label", { class: "syn-field" }, h("span", { class: "syn-field-label" }, label), h("span", { class: "syn-field-control" }, control));
    const form = h(
      "div",
      { class: "sec-dialog" },
      field("Domain", address),
      field("Port", port),
      hint("A domain name, an https:// address or an IP address. Port 443 unless the site uses another one (for example 8443, or 993 for IMAP)."),
    );
    modal({
      title: "Add a domain",
      body: form,
      within: ctx.root,
      actions: [
        { label: "Cancel", variant: "ghost", onClick: (close) => close() },
        {
          label: "Add and check",
          variant: "primary",
          keepOpen: true,
          onClick: async (close) => {
            const value = address.value.trim();
            if (!value) {
              address.focus();
              return;
            }
            const portValue = port.value.trim() ? Number(port.value) : undefined;
            const ok = await call(() => ctx.api.post<CertView>("/api/security/certificates", { host: value, port: portValue }));
            if (!ok) return;
            close();
            const added = view.items.find((item) => item.custom && (item.host === value.toLowerCase() || value.toLowerCase().includes(item.host)));
            if (added) {
              opened.add(added.key);
              selected = added.key;
              render();
              ctx.toast.success(`${nameOf(added)}: ${STATUS_LABEL[added.status].toLowerCase()}${added.daysLeft !== null && added.daysLeft >= 0 ? `, ${daysText(added).toLowerCase()}` : ""}.`);
            }
          },
        },
      ],
    });
    address.addEventListener("keydown", (event) => {
      if (event.key === "Enter") (form.closest(".modal")?.querySelector(".btn-primary") as HTMLButtonElement | null)?.click();
    });
    window.setTimeout(() => address.focus(), 50);
  }

  function settingsDialog(): void {
    const days = h("input", { class: "input syn-number", type: "number", min: "1", max: "90", value: String(view.warnDays) }) as HTMLInputElement;
    modal({
      title: "Certificate Settings",
      within: ctx.root,
      body: h(
        "div",
        { class: "sec-dialog" },
        h("label", { class: "syn-field" }, h("span", { class: "syn-field-label" }, "Notify before expiry"), h("span", { class: "syn-field-control" }, days, h("span", { class: "syn-unit muted" }, "days"))),
        hint(`1 to 90 days. Administrators also hear ${formatCount(view.criticalDays)} days before, when a certificate expires and when a check keeps failing. RAST checks every 6 hours.`),
      ),
      actions: [
        { label: "Cancel", variant: "ghost", onClick: (close) => close() },
        {
          label: "Save",
          variant: "primary",
          keepOpen: true,
          onClick: async (close) => {
            const value = Math.round(Number(days.value));
            if (!Number.isFinite(value) || value < 1 || value > 90) {
              ctx.toast.error("Choose 1 to 90 days.");
              return;
            }
            if (await call(() => ctx.api.put<CertView>("/api/security/certificates/settings", { warnDays: value }), "Saved.")) close();
          },
        },
      ],
    });
    window.setTimeout(() => days.focus(), 50);
  }

  // ---- Rows ------------------------------------------------------------------------

  function detail(item: CertItem): HTMLElement {
    const r = item.result;
    const parts: Array<HTMLElement | null> = [];
    if (item.status !== "ok" && item.status !== "pending") {
      const kind = STATUS_TONE[item.status] === "error" ? "error" : "warn";
      const message =
        item.status === "error"
          ? r?.error ?? "The check failed."
          : item.status === "untrusted"
            ? r?.trustError ?? "Browsers would show a warning."
            : item.status === "expired"
              ? "Visitors see a warning until it is renewed."
              : `Renew it before ${r?.notAfter ? formatDate(r.notAfter) : "it expires"}. Let's Encrypt (certbot) and Cloudflare renew theirs by themselves about 30 days ahead.`;
      parts.push(banner({ kind, title: `${STATUS_LABEL[item.status]} · ${daysText(item)}`, message }));
    }
    parts.push(
      kvList([
        ["Status", badge(item.status === "ok" ? `${STATUS_LABEL.ok} · ${daysText(item).toLowerCase()}` : STATUS_LABEL[item.status], STATUS_TONE[item.status])],
        ["Issued by", r?.issuer ?? null],
        ["Issued to", r?.subject ?? null],
        ["Valid from", r?.notBefore ? formatDateTime(r.notBefore) : null],
        ["Valid until", r?.notAfter ? formatDateTime(r.notAfter) : null],
        ["Trusted", r && !r.error ? (r.trusted ? "Yes, browsers accept it" : r.trustError ?? "No") : null],
        ["Names", r?.names.length ? `${r.names.join(", ")}${r.namesMore ? ` and ${formatCount(r.namesMore)} more` : ""}` : null],
        ["Connected to", r?.address ? `${r.address}${r.protocol ? ` · ${r.protocol}` : ""}` : null],
        ["Found in", item.sources.join(", ")],
        ["Checked", r ? `${relativeTime(r.checkedAt)} (${formatDateTime(r.checkedAt)})` : "Not yet"],
      ]),
    );
    if (r?.fingerprint || r?.serial) {
      parts.push(
        h(
          "details",
          { class: "sec-raw" },
          h("summary", {}, "Serial number and fingerprint"),
          kvList([
            ["Serial", r.serial ? h("code", { class: "sec-wrap" }, r.serial) : null],
            ["SHA-256", r.fingerprint ? h("code", { class: "sec-wrap" }, r.fingerprint) : null],
          ]),
        ),
      );
    }
    parts.push(
      h(
        "div",
        { class: "syn-item-actions" },
        h("button", { class: "btn btn-sm", type: "button", onClick: () => void checkOne(item) }, iconSvg("refresh", 14), "Check again"),
        h("button", { class: "btn btn-sm btn-ghost", type: "button", onClick: () => void hideOrRemove(item) }, item.custom ? "Remove" : "Hide"),
      ),
    );
    return h("div", { class: "sec-dialog" }, ...parts.filter((part): part is HTMLElement => part !== null));
  }

  function row(item: CertItem): HTMLElement {
    const mark = STATUS_MARK[item.status];
    const r = item.result;
    const date = r?.notAfter && !r.error ? formatDate(r.notAfter) : STATUS_LABEL[item.status];
    const subtitle: string[] = [];
    if (r?.error) subtitle.push(r.error);
    else {
      if (r?.issuer) subtitle.push(`(${r.issuer})`);
      if (item.status !== "ok" && item.status !== "pending") subtitle.push(item.status === "untrusted" ? r?.trustError ?? STATUS_LABEL.untrusted : daysText(item));
      subtitle.push(item.sources.join(", "));
    }
    const badgeIcon = mark === "ok" ? "check" : mark === "off" ? "clock" : "warning";
    return expandRow({
      icon: h("span", {}, iconSvg("lock", 26), h("span", { class: `syn-item-badge is-${mark}` }, iconSvg(badgeIcon, 10))),
      title: [nameOf(item), h("span", { class: `syn-date is-${mark}` }, ` - ${date}`)],
      subtitle: [subtitle.filter(Boolean).join(" · ")],
      open: opened.has(item.key),
      selected: selected === item.key,
      detail: () => detail(item),
      onToggle: (open) => {
        if (open) opened.add(item.key);
        else opened.delete(item.key);
      },
      onSelect: () => {
        selected = selected === item.key ? null : item.key;
        render();
      },
    });
  }

  function render(): void {
    const v = view;
    const count = (statuses: Status[]): number => v.items.filter((item) => statuses.includes(item.status)).length;
    const soon = count(["warning", "critical"]);
    const bad = count(["expired", "error", "untrusted"]);
    const parts = [plural(v.items.length, "domain")];
    if (soon) parts.push(`${formatCount(soon)} expiring within ${formatCount(v.warnDays)} days`);
    if (bad) parts.push(`${formatCount(bad)} need a look`);
    status.textContent = v.checking
      ? "Checking now…"
      : `${parts.join(" · ")} · ${v.checkedAt ? `checked ${relativeTime(v.checkedAt)}, next ${untilText(v.nextCheckAt)}` : "first check shortly"}`;
    const wasOpen = listHost.querySelector<HTMLDetailsElement>("details.sec-hidden")?.open ?? false;
    const blocks: HTMLElement[] = [];
    blocks.push(
      v.items.length
        ? h("div", { class: "syn-list", role: "list" }, ...v.items.map(row))
        : emptyList("No domains yet. RAST looks in its public address, Cloudflare Tunnel, nginx, Apache and Caddy; Add watches any other site."),
    );
    if (v.hidden.length) {
      const fold = h(
        "details",
        { class: "sec-raw sec-hidden" },
        h("summary", {}, `Hidden domains (${formatCount(v.hidden.length)})`),
        h(
          "ul",
          { class: "sec-hidden-list" },
          ...v.hidden.map((item) =>
            h(
              "li",
              {},
              h("span", {}, nameOf(item)),
              h("span", { class: "small muted" }, item.sources.join(", ")),
              h("button", { class: "btn btn-sm btn-ghost", type: "button", onClick: () => void call(() => ctx.api.post<CertView>("/api/security/certificates/restore", bodyOf(item)), `${nameOf(item)} is back on the list.`) }, "Show again"),
            ),
          ),
        ),
      ) as HTMLDetailsElement;
      fold.open = wasOpen;
      blocks.push(fold);
    }
    blocks.push(hint("RAST checks each domain by connecting to it, so it reads the certificate visitors get, including Cloudflare's."));
    listHost.replaceChildren(...blocks);
  }

  render();
  const realtime = getRealtime(ctx.events);
  const refresh = debounceTask(() => void load(), 300);
  const stops = [
    realtime.on<{ part?: string }>("security.changed", (data) => {
      if (!data || data.part === "certificates") refresh.run();
    }),
    realtime.onResync(() => refresh.run()),
  ];
  // Days left and "checked … ago" move on by themselves.
  const tick = window.setInterval(() => {
    if (document.visibilityState === "visible") void load();
  }, 5 * 60_000);
  return () => {
    disposed = true;
    window.clearInterval(tick);
    refresh.cancel();
    for (const stop of stops) stop();
  };
}
