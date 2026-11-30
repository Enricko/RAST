// Control Panel → Certificates: the SSL certificates of this server's domains
// (found in RAST's address and the tunnel / web server configuration, or added
// here), how long each has left, and a notification for administrators before
// one expires. RAST checks them every 6 hours; "Check now" checks at once.
// Live through `security.changed` (part "certificates").

import "./security.css";
import { apiErrorMessage } from "../../core/api";
import { badge, banner, kvList, type Tone } from "../../core/components";
import { h } from "../../core/dom";
import { formatCount, formatDate, formatDateTime, relativeTime } from "../../core/format";
import { iconSvg } from "../../core/icons";
import { debounceTask, getRealtime } from "../../core/realtime";
import { confirmDialog, modal } from "../../core/ui";
import { pageIntro, type TabRenderContext } from "./common";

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

export async function renderCertificatesTab(tab: TabRenderContext): Promise<(() => void) | void> {
  const { ctx, host, actions } = tab;
  host.replaceChildren();
  actions.replaceChildren();
  let view: CertView | null = null;
  let disposed = false;
  // Open dialogs that follow the live list.
  const live = new Map<HTMLElement, (v: CertView) => void>();
  const keepLive = (el: HTMLElement, draw: (v: CertView) => void): void => {
    live.set(el, draw);
    if (view) draw(view);
  };

  const checkButton = h("button", { class: "btn btn-sm", type: "button", onClick: () => void checkAll() }, iconSvg("refresh", 14), "Check now") as HTMLButtonElement;
  const settingsButton = h("button", { class: "btn btn-sm btn-ghost", type: "button", title: "When to warn", onClick: () => settingsDialog() }, iconSvg("settings", 14), "Alerts");
  const addButton = h("button", { class: "btn btn-sm btn-primary", type: "button", onClick: () => addDialog() }, iconSvg("plus", 14), "Add domain");
  actions.append(settingsButton, checkButton, addButton);
  const content = h("div", { class: "sec-page" }, h("div", { class: "loading-block" }, h("span", { class: "spinner" }), h("span", { class: "muted" }, "Loading certificates…")));
  host.append(pageIntro(null, "SSL certificates of this server's domains. RAST checks them every 6 hours and tells administrators before one expires."), content);

  async function load(quiet = false): Promise<void> {
    try {
      view = await ctx.api.get<CertView>("/api/security/certificates");
      if (!disposed) render();
    } catch (error) {
      if (disposed || (quiet && view)) return;
      content.replaceChildren(
        h(
          "div",
          { class: "error-state" },
          h("div", { class: "error-title" }, "Could not load certificates"),
          h("div", { class: "error-detail" }, apiErrorMessage(error)),
          h("button", { class: "btn btn-sm", type: "button", onClick: () => void load() }, "Retry"),
        ),
      );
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

  // ---- Pieces ---------------------------------------------------------------

  const plural = (n: number, one: string, many = `${one}s`): string => `${formatCount(n)} ${n === 1 ? one : many}`;
  const name = (item: CertItem): string => (item.port === 443 ? item.host : `${item.host}:${item.port}`);
  const body = (item: CertItem) => ({ host: item.host, port: item.port });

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

  function lineFor(item: CertItem): string {
    const r = item.result;
    if (!r) return "Waiting for the first check";
    if (r.error) return r.error;
    const parts: string[] = [];
    if (r.issuer) parts.push(r.issuer);
    if (r.notAfter) parts.push(`${item.status === "expired" ? "expired" : "until"} ${formatDate(r.notAfter)}`);
    if (!r.trusted && r.trustError && item.status !== "expired") parts.push(r.trustError);
    return parts.join(" · ");
  }

  function row(item: CertItem): HTMLElement {
    const open = (): void => detailDialog(item.key);
    const tone = STATUS_TONE[item.status];
    return h(
      "li",
      {
        class: `sec-cert is-${item.status}`,
        tabIndex: 0,
        role: "button",
        ariaLabel: `${name(item)}: ${STATUS_LABEL[item.status]}`,
        onClick: open,
        onKeyDown: (event: KeyboardEvent) => {
          if (event.key === "Enter" || event.key === " ") {
            event.preventDefault();
            open();
          }
        },
      },
      h("span", { class: `sec-cert-dot is-${tone}`, ariaHidden: true }),
      h(
        "div",
        { class: "sec-cert-main" },
        h("div", { class: "sec-cert-name" }, name(item)),
        h("div", { class: "sec-cert-line small muted", title: lineFor(item) }, lineFor(item)),
      ),
      badge(item.status === "ok" || item.status === "warning" || item.status === "critical" || item.status === "expired" ? daysText(item) : STATUS_LABEL[item.status], tone),
    );
  }

  // ---- Dialogs ----------------------------------------------------------------

  function find(v: CertView, key: string): CertItem | undefined {
    return v.items.find((item) => item.key === key) ?? v.hidden.find((item) => item.key === key);
  }

  function detailDialog(key: string): void {
    const box = h("div", { class: "sec-dialog" });
    let current: CertItem | undefined;
    keepLive(box, (v) => {
      current = find(v, key);
      if (!current) {
        box.replaceChildren(h("p", { class: "muted" }, "This domain left the list."));
        return;
      }
      const item = current;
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
      const rows: Array<[string, string | Node | null]> = [
        ["Status", badge(STATUS_LABEL[item.status], STATUS_TONE[item.status])],
        ["Domain", name(item)],
        ["Issued by", r?.issuer ?? null],
        ["Issued to", r?.subject ?? null],
        ["Valid from", r?.notBefore ? formatDateTime(r.notBefore) : null],
        ["Valid until", r?.notAfter ? `${formatDateTime(r.notAfter)} (${daysText(item).toLowerCase()})` : null],
        ["Trusted", r && !r.error ? (r.trusted ? "Yes, browsers accept it" : r.trustError ?? "No") : null],
        ["Names", r?.names.length ? `${r.names.join(", ")}${r.namesMore ? ` and ${formatCount(r.namesMore)} more` : ""}` : null],
        ["Connected to", r?.address ? `${r.address}${r.protocol ? ` · ${r.protocol}` : ""}` : null],
        ["Found in", item.sources.join(", ")],
        ["Checked", r ? `${relativeTime(r.checkedAt)} (${formatDateTime(r.checkedAt)})` : "Not yet"],
      ];
      parts.push(kvList(rows));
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
      box.replaceChildren(...parts.filter((p): p is HTMLElement => p !== null));
    });
    const first = view ? find(view, key) : undefined;
    modal({
      title: first ? name(first) : "Certificate",
      body: box,
      wide: true,
      within: ctx.root,
      onClose: () => live.delete(box),
      actions: [
        {
          label: first?.hidden ? "Show again" : first?.custom ? "Remove" : "Hide",
          variant: "ghost",
          keepOpen: true,
          onClick: async (close) => {
            if (!current) return close();
            const item = current;
            if (item.hidden) {
              if (await call(() => ctx.api.post<CertView>("/api/security/certificates/restore", body(item)), `${name(item)} is back on the list.`)) close();
              return;
            }
            const ok = await confirmDialog({
              title: item.custom ? `Remove ${name(item)}` : `Hide ${name(item)}`,
              message: item.custom
                ? "RAST stops checking it."
                : "RAST stops checking it. It stays under Hidden domains, where Show again brings it back.",
              confirmLabel: item.custom ? "Remove" : "Hide",
              within: ctx.root,
            });
            if (ok && (await call(() => ctx.api.post<CertView>("/api/security/certificates/remove", body(item)), item.custom ? "Removed." : "Hidden."))) close();
          },
        },
        {
          label: "Check again",
          variant: "ghost",
          keepOpen: true,
          onClick: async () => {
            if (!current || current.hidden) return;
            const item = current;
            await call(() => ctx.api.post<CertView>("/api/security/certificates/check", body(item)), `${name(item)} checked.`);
          },
        },
        { label: "Done", variant: "primary", onClick: (close) => close() },
      ],
    });
  }

  function addDialog(): void {
    const address = h("input", { class: "input", type: "text", placeholder: "shop.example.com", spellcheck: false, autocomplete: "off" }) as HTMLInputElement;
    const port = h("input", { class: "input", type: "number", min: "1", max: "65535", placeholder: "443" }) as HTMLInputElement;
    const field = (label: string, input: HTMLElement, hint?: string): HTMLElement =>
      h("label", { class: "field" }, h("span", { class: "field-label" }, label), input, hint ? h("span", { class: "field-hint" }, hint) : null);
    const form = h(
      "div",
      { class: "sec-dialog" },
      field("Domain", address, "A domain name, an https:// address or an IP address."),
      field("Port", port, "443 unless the site uses another port (for example 8443 or 993 for IMAP)."),
    );
    modal({
      title: "Add a domain",
      body: form,
      within: ctx.root,
      actions: [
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
            const added = view?.items.find((item) => item.custom && (item.host === value.toLowerCase() || value.toLowerCase().includes(item.host)));
            if (added) ctx.toast.success(`${name(added)}: ${STATUS_LABEL[added.status].toLowerCase()}${added.daysLeft !== null && added.daysLeft >= 0 ? `, ${daysText(added).toLowerCase()}` : ""}.`);
          },
        },
      ],
    });
    address.addEventListener("keydown", (event) => {
      if (event.key === "Enter") (form.closest(".modal")?.querySelector(".btn-primary") as HTMLButtonElement | null)?.click();
    });
    address.focus();
  }

  function settingsDialog(): void {
    const days = h("input", { class: "input", type: "number", min: "1", max: "90", value: String(view?.warnDays ?? 14) }) as HTMLInputElement;
    const form = h(
      "div",
      { class: "sec-dialog" },
      h("label", { class: "field" }, h("span", { class: "field-label" }, "Warn this many days before a certificate expires"), days, h("span", { class: "field-hint" }, "1 to 90 days. Administrators also hear 3 days before, when one expires and when a check keeps failing.")),
    );
    modal({
      title: "Certificate alerts",
      body: form,
      within: ctx.root,
      actions: [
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
    days.focus();
  }

  async function checkAll(): Promise<void> {
    await call(() => ctx.api.post<CertView>("/api/security/certificates/check", {}));
  }

  // ---- Page ---------------------------------------------------------------------

  function render(): void {
    if (!view) return;
    const v = view;
    checkButton.disabled = v.checking;
    checkButton.replaceChildren(v.checking ? h("span", { class: "spinner" }) : iconSvg("refresh", 14), v.checking ? "Checking…" : "Check now");
    const count = (statuses: Status[]): number => v.items.filter((item) => statuses.includes(item.status)).length;
    const soon = count(["warning", "critical"]);
    const bad = count(["expired", "error", "untrusted"]);
    const parts = [plural(v.items.length, "domain")];
    if (soon) parts.push(`${formatCount(soon)} expiring within ${formatCount(v.warnDays)} days`);
    if (bad) parts.push(`${formatCount(bad)} need a look`);
    const summary = h(
      "div",
      { class: "sec-summary" },
      h("span", { class: `sec-summary-icon is-${bad ? "error" : soon ? "warn" : "ok"}` }, iconSvg(bad || soon ? "warning" : "lock", 18)),
      h("div", {}, h("strong", {}, parts.join(" · ")), h("div", { class: "small muted" }, v.checking ? "Checking now…" : v.checkedAt ? `Checked ${relativeTime(v.checkedAt)} · next check ${untilText(v.nextCheckAt)}` : "The first check runs shortly.")),
    );
    const blocks: HTMLElement[] = [summary];
    if (v.items.length) {
      blocks.push(h("ul", { class: "sec-cert-list" }, ...v.items.map(row)));
    } else {
      blocks.push(
        h(
          "div",
          { class: "empty-state" },
          h("div", { class: "empty-title" }, "No domains yet"),
          h("div", { class: "empty-detail muted" }, "RAST looks in its public address, Cloudflare Tunnel, nginx, Apache and Caddy. Add a domain to watch any other site."),
        ),
      );
    }
    if (v.hidden.length) {
      const list = h(
        "ul",
        { class: "sec-hidden-list" },
        ...v.hidden.map((item) =>
          h(
            "li",
            {},
            h("span", {}, name(item)),
            h("span", { class: "small muted" }, item.sources.join(", ")),
            h("button", { class: "btn btn-sm btn-ghost", type: "button", onClick: () => void call(() => ctx.api.post<CertView>("/api/security/certificates/restore", body(item)), `${name(item)} is back on the list.`) }, "Show again"),
          ),
        ),
      );
      const details = h("details", { class: "sec-raw" }, h("summary", {}, `Hidden domains (${formatCount(v.hidden.length)})`), list);
      blocks.push(details);
    }
    // Keep a hidden-list fold open across live redraws.
    const wasOpen = content.querySelector<HTMLDetailsElement>("details.sec-raw")?.open ?? false;
    content.replaceChildren(...blocks);
    const fold = content.querySelector<HTMLDetailsElement>("details.sec-raw");
    if (fold && wasOpen) fold.open = true;
    for (const [el, draw] of live) {
      if (el.isConnected) draw(v);
      else live.delete(el);
    }
  }

  await load();
  const realtime = getRealtime(ctx.events);
  const refresh = debounceTask(() => void load(true), 300);
  const stops = [
    realtime.on<{ part?: string }>("security.changed", (data) => {
      if (!data || data.part === "certificates") refresh.run();
    }),
    realtime.onResync(() => refresh.run()),
  ];
  // Days left and "checked … ago" move on by themselves.
  const tick = window.setInterval(() => {
    if (document.visibilityState === "visible") void load(true);
  }, 5 * 60_000);
  return () => {
    disposed = true;
    window.clearInterval(tick);
    refresh.cancel();
    for (const stop of stops) stop();
    live.clear();
  };
}
