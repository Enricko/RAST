// Control Panel → Mail: the mail domain; the ways mail comes in (Cloudflare
// Email Routing, RAST's own SMTP server, mailboxes elsewhere over IMAP, a
// mail service's webhook); how it leaves (Cloudflare Email Sending, an SMTP
// service, or straight to other servers with DKIM); the DNS records all of
// it needs; and the addresses: one per account by itself, shared ones for
// accounts and groups.

import { sharedDialog } from "../../core/shared-dialog";
import "../mail/mail.css";

import { apiErrorMessage } from "../../core/api";
import { badge, card, codeValue, copyButton, segmented, switchControl } from "../../core/components";
import { h } from "../../core/dom";
import { formatCount, relativeTime } from "../../core/format";
import { iconSvg } from "../../core/icons";
import { debounceTask, getRealtime } from "../../core/realtime";
import type { GroupSummary, Page, User } from "../../core/types";
import { confirmDialog, modal, promptDialog } from "../../core/ui";
import { pageIntro, type TabRenderContext } from "./common";
import { emptyList, hint as panelHint, panelSection, tabStrip, toolbar, toolButton, valueRow } from "./panel";

interface Member {
  kind: "user" | "group";
  id: number;
  name: string;
}

interface AdminAddress {
  id: number;
  address: string;
  kind: "personal" | "shared";
  user: { id: number; username: string | null } | null;
  displayName: string;
  enabled: boolean;
  messages: number;
  members: Member[];
}

interface Last {
  at: number;
  to: string;
  ok: boolean;
  detail: string;
}

type Security = "tls" | "starttls" | "none";

interface QueueItem {
  id: number;
  messageId: number;
  domain: string;
  recipients: string[];
  attempts: number;
  nextAt: number;
  status: "queued" | "working" | "failed" | "sent";
  detail: string;
  createdAt: number;
  subject: string;
}

interface ServerSettings {
  hostname: string;
  receive: boolean;
  port: number;
  bind: string;
  certPath: string;
  keyPath: string;
}

interface FetchAccount {
  id: number;
  addressId: number | null;
  address: string | null;
  host: string;
  port: number;
  security: Security;
  username: string;
  folder: string;
  keepCopy: boolean;
  enabled: boolean;
  fetched: number;
  lastCheck: number | null;
  lastOk: number | null;
  lastError: string;
}

interface DnsRecord {
  kind: string;
  name: string;
  value: string;
  purpose: string;
  found: string[];
  state: "ok" | "missing" | "different" | "info";
  note: string;
}

interface MailAdmin {
  domain: string | null;
  suggestedDomain: string | null;
  sending: { mode: "off" | "relay" | "direct"; queue: { waiting: number; items: QueueItem[] } };
  dkim: { selector: string; recordName: string; recordValue: string; createdAt: number } | null;
  server: {
    hostname: string;
    settings: ServerSettings;
    status: { running: boolean; port: number; tls: boolean; detail: string };
    last: Last | null;
    helper: boolean;
    allowCommands: string;
  };
  fetch: FetchAccount[];
  hook: { keySet: boolean; last: Last | null; publicUrl: boolean };
  smtp: { host: string; port: number; security: Security; username: string; hasPassword: boolean; cloudflare: boolean } | null;
  cloudflareSmtp: { host: string; port: number; security: "tls"; username: string };
  inbound: { url: string | null; secretSet: boolean; last: Last | null; worker: string };
  addresses: AdminAddress[];
}

interface Preset {
  id: string;
  label: string;
  host: string;
  port: number;
  security: Security;
  user?: string;
  hint: string;
}

/** SMTP services mail can leave through. */
const SMTP_PRESETS: Preset[] = [
  { id: "gmail", label: "Gmail / Google Workspace", host: "smtp.gmail.com", port: 587, security: "starttls", hint: "User name: the Gmail address. Password: an app password." },
  { id: "microsoft", label: "Microsoft 365 / Outlook", host: "smtp.office365.com", port: 587, security: "starttls", hint: "User name: the mailbox address." },
  { id: "ses", label: "Amazon SES", host: "email-smtp.us-east-1.amazonaws.com", port: 587, security: "starttls", hint: "SMTP credentials from SES. Put your region in the server name." },
  { id: "mailgun", label: "Mailgun", host: "smtp.mailgun.org", port: 587, security: "starttls", hint: "User name: an SMTP login such as postmaster@your domain." },
  { id: "sendgrid", label: "SendGrid", host: "smtp.sendgrid.net", port: 587, security: "starttls", user: "apikey", hint: "Password: a SendGrid API key." },
  { id: "brevo", label: "Brevo", host: "smtp-relay.brevo.com", port: 587, security: "starttls", hint: "User name and password: Brevo's SMTP login and key." },
  { id: "postmark", label: "Postmark", host: "smtp.postmarkapp.com", port: 587, security: "starttls", hint: "User name and password: the server API token." },
  { id: "resend", label: "Resend", host: "smtp.resend.com", port: 465, security: "tls", user: "resend", hint: "Password: a Resend API key." },
  { id: "zoho", label: "Zoho Mail", host: "smtp.zoho.com", port: 465, security: "tls", hint: "User name: the Zoho address." },
  { id: "other", label: "Another SMTP server", host: "", port: 587, security: "starttls", hint: "" },
];

/** Mailboxes mail can be fetched from. */
const IMAP_PRESETS: Preset[] = [
  { id: "gmail", label: "Gmail / Google Workspace", host: "imap.gmail.com", port: 993, security: "tls", hint: "Password: an app password." },
  { id: "microsoft", label: "Microsoft 365 / Outlook", host: "outlook.office365.com", port: 993, security: "tls", hint: "" },
  { id: "zoho", label: "Zoho Mail", host: "imap.zoho.com", port: 993, security: "tls", hint: "" },
  { id: "yahoo", label: "Yahoo Mail", host: "imap.mail.yahoo.com", port: 993, security: "tls", hint: "Password: an app password." },
  { id: "icloud", label: "iCloud Mail", host: "imap.mail.me.com", port: 993, security: "tls", hint: "Password: an app-specific password." },
  { id: "other", label: "Another IMAP server (cPanel, hosting, …)", host: "", port: 993, security: "tls", hint: "" },
];

const SECURITY_OPTIONS: Array<[Security, string]> = [
  ["tls", "TLS"],
  ["starttls", "STARTTLS"],
  ["none", "None"],
];

type TileState = "ok" | "off" | "warn";

/** Control Panel → Mail for administrators: a tab per part, like Network. */
const MAIL_TABS = [
  { id: "domain", label: "Domain" },
  { id: "receiving", label: "Receiving" },
  { id: "sending", label: "Sending" },
  { id: "dns", label: "DNS records" },
];

interface UserMailOverview {
  domain: string | null;
  addresses: Array<{
    id: number;
    address: string;
    kind: "personal" | "shared";
    name: string;
    counts?: { inbox?: number; spam?: number; drafts?: number };
  }>;
  sending: boolean;
  receiving: boolean;
  maxMessage: number;
}

async function renderUserMailTab(tab: TabRenderContext): Promise<() => void> {
  const { ctx, host, actions } = tab;
  host.replaceChildren();
  actions.replaceChildren();

  let disposed = false;
  let loadToken = 0;

  const content = h("div", { class: "cp-grid" });
  host.append(
    pageIntro(
      "Your mail",
      "Read-only status of your personal and shared email addresses. Mail server settings are managed by administrators.",
    ),
    content,
  );

  async function load(silent = false): Promise<void> {
    const token = ++loadToken;
    if (!silent) {
      content.replaceChildren(
        h("div", { class: "loading-block cp-span-2" }, h("span", { class: "spinner" }), h("span", { class: "muted" }, "Loading mail status…")),
      );
    }
    try {
      const overview = await ctx.api.get<UserMailOverview>("/api/mail");
      if (disposed || token !== loadToken) return;

      const canOpenMail = ctx.store.get().permissions?.apps?.mail?.allowed !== false;
      actions.replaceChildren();
      if (canOpenMail) {
        actions.appendChild(
          h(
            "button",
            { class: "btn btn-sm", type: "button", onClick: () => ctx.openApp("mail") },
            iconSvg("mail", 15),
            "Open Mail",
          ),
        );
      }

      const addressBody: Array<Node> = [];
      if (!overview.domain) {
        addressBody.push(
          h("div", { class: "muted small" }, "No mail domain is configured yet. An administrator sets up the domain in Control Panel → Mail."),
        );
      } else if (overview.addresses.length === 0) {
        addressBody.push(h("div", { class: "muted small" }, "No email addresses are assigned to your account."));
      } else {
        const tbody = h("tbody");
        for (const item of overview.addresses) {
          const unread = item.counts?.inbox ?? 0;
          tbody.appendChild(
            h(
              "tr",
              {},
              h("td", { class: "mono small" }, item.address),
              h("td", {}, badge(item.kind === "shared" ? "Shared" : "Personal", item.kind === "shared" ? "info" : "neutral")),
              h("td", { class: "num small muted" }, unread > 0 ? `${unread} unread` : "—"),
              h("td", { class: "actions-col" }, copyButton(item.address, `Copy ${item.address}`)),
            ),
          );
        }
        addressBody.push(
          h(
            "div",
            { class: "table-wrap" },
            h(
              "table",
              { class: "table" },
              h("thead", {}, h("tr", {}, h("th", {}, "Address"), h("th", {}, "Type"), h("th", { class: "num" }, "Inbox"), h("th", { class: "actions-col" }, ""))),
              tbody,
            ),
          ),
        );
      }

      content.replaceChildren(
        card({
          title: "Service status",
          subtitle: overview.domain ? `Domain: ${overview.domain}` : "Domain not configured",
          actions: badge("Read-only", "neutral"),
          children: [
            h(
              "div",
              { class: "stat-row" },
              h(
                "div",
                { class: "stat-inline" },
                h("div", { class: "stat-label" }, "Receiving"),
                h("div", { class: "stat-value-sm" }, overview.receiving ? "Active" : "Not configured"),
              ),
              h(
                "div",
                { class: "stat-inline" },
                h("div", { class: "stat-label" }, "Sending"),
                h("div", { class: "stat-value-sm" }, overview.sending ? "Active" : "Disabled"),
              ),
              h(
                "div",
                { class: "stat-inline" },
                h("div", { class: "stat-label" }, "Addresses"),
                h("div", { class: "stat-value-sm" }, String(overview.addresses.length)),
              ),
            ),
          ],
        }),
        card({
          title: "Your addresses",
          subtitle: "Personal address and shared mailboxes you can access",
          children: addressBody,
        }),
      );
    } catch (error) {
      if (disposed || token !== loadToken) return;
      const forbidden = Boolean(error && typeof error === "object" && "status" in error && (error as { status: number }).status === 403);
      content.replaceChildren(
        h(
          "div",
          { class: forbidden ? "empty-state cp-span-2" : "error-state cp-span-2" },
          h("div", { class: forbidden ? "empty-title" : "error-title" }, forbidden ? "Mail access is restricted" : "Could not load mail status"),
          h("div", { class: forbidden ? "empty-detail" : "error-detail" }, forbidden ? "Your account does not have permission to use Mail." : apiErrorMessage(error)),
          forbidden ? null : h("button", { class: "btn btn-sm", type: "button", onClick: () => void load() }, "Retry"),
        ),
      );
    }
  }

  await load();
  const realtime = getRealtime(ctx.events);
  const refresh = debounceTask(() => void load(true), 300);
  const stops = [
    realtime.on("mail.changed", () => refresh.run()),
    realtime.on("access.changed", () => refresh.run()),
    realtime.on("group.changed", () => refresh.run()),
    realtime.onResync(() => refresh.run()),
  ];
  return () => {
    disposed = true;
    refresh.cancel();
    for (const stop of stops) stop();
  };
}

export async function renderMailTab(tab: TabRenderContext): Promise<(() => void) | void> {
  if (!tab.ctx.store.isAdmin()) {
    return renderUserMailTab(tab);
  }
  const { ctx, host, actions } = tab;
  host.replaceChildren();
  actions.replaceChildren();
  let view: MailAdmin | null = null;
  let disposed = false;
  // Parts of open dialogs that show live state (the queue, the server, the
  // last message each way brought in): every new view redraws them, and a
  // part whose dialog closed drops out. Form fields being typed in stay.
  const live = new Map<HTMLElement, (v: MailAdmin) => void>();
  const keepLive = (el: HTMLElement, draw: (v: MailAdmin) => void): void => {
    live.set(el, draw);
  };
  let current = MAIL_TABS.some((t) => t.id === tab.section) ? (tab.section as string) : "domain";
  const content = h("div", { class: "syn-body" });
  const strip = tabStrip(MAIL_TABS, current, (id) => {
    current = id;
    strip.set(id);
    ctx.saveState({ tab: "mail", section: id });
    render();
  });
  host.append(h("div", { class: "syn-page" }, strip.el, content));

  /** `quiet`: a live refresh keeps what is shown when it fails. */
  async function load(quiet = false): Promise<void> {
    try {
      view = await ctx.api.get<MailAdmin>("/api/mail/admin");
      if (!disposed) render();
    } catch (error) {
      if (quiet && view) return;
      content.replaceChildren(h("div", { class: "error-state" }, h("div", { class: "error-title" }, "Could not load Mail"), h("div", { class: "error-detail" }, apiErrorMessage(error))));
    }
  }

  async function call(run: () => Promise<MailAdmin>, done?: string): Promise<boolean> {
    try {
      view = await run();
      render();
      if (done) ctx.toast.success(done);
      return true;
    } catch (error) {
      ctx.toast.error(apiErrorMessage(error));
      // Put a switch that did not take back to what the server has.
      render();
      return false;
    }
  }

  // ---- Small pieces ---------------------------------------------------------
  const field = (label: string, input: HTMLElement, hint?: string | HTMLElement): HTMLElement =>
    h("label", { class: "field" }, h("span", { class: "field-label" }, label), input, hint ? h("span", { class: "field-hint" }, hint) : null);
  const input = (attrs: Record<string, unknown>): HTMLInputElement => h("input", { class: "input", type: "text", spellcheck: false, autocomplete: "off", ...attrs }) as HTMLInputElement;
  const select = <T extends string>(options: Array<[T, string]>, value: T): HTMLSelectElement =>
    h("select", { class: "input" }, ...options.map(([v, label]) => h("option", { value: v, selected: v === value }, label))) as HTMLSelectElement;
  const note = (text: string, tone: "muted" | "ok" | "warn" = "muted"): HTMLElement => h("p", { class: `small ${tone === "muted" ? "muted" : tone === "ok" ? "mail-ok" : "mail-warn"}` }, text);
  const lastLine = (last: Last | null, what: string): HTMLElement | null =>
    last ? note(last.ok ? `Last ${what}: ${relativeTime(last.at)} for ${last.to}.` : `Last refused: ${last.to || "?"} (${last.detail}), ${relativeTime(last.at)}.`, last.ok ? "muted" : "warn") : null;
  const codeBlock = (text: string, label: string): HTMLElement => h("div", { class: "mail-code" }, h("pre", {}, text), copyButton(text, label));
  const step = (n: number, title: string, body: Node): HTMLElement => h("li", { class: "mail-step" }, h("span", { class: "mail-step-n" }, String(n)), h("div", {}, h("strong", {}, title), body));
  const stepBody = (...children: Array<Node | string | null>): HTMLElement => h("div", { class: "mail-step-body" }, ...children);
  const hint = (text: string): HTMLElement => h("span", { class: "small muted" }, text);

  // ---- Parts ----------------------------------------------------------------
  interface Way {
    id: "worker" | "server" | "fetch" | "hook";
    icon: string;
    name: string;
    about: string;
    on: boolean;
    status: string;
    state: TileState;
    open: () => void;
  }

  function ways(v: MailAdmin): Way[] {
    const worker = v.inbound;
    const server = v.server;
    const fetchOn = v.fetch.filter((f) => f.enabled);
    const fetchErrors = fetchOn.filter((f) => f.lastError);
    const lastText = (last: Last | null, waiting: string): [string, TileState] =>
      last ? (last.ok ? [`Mail ${relativeTime(last.at)}`, "ok"] : [`Refused mail ${relativeTime(last.at)}`, "warn"]) : [waiting, "warn"];
    const [workerStatus, workerState] = worker.secretSet ? lastText(worker.last, "Waiting for mail") : ["Off", "off" as TileState];
    const [serverStatus, serverState]: [string, TileState] = !server.settings.receive
      ? ["Off", "off"]
      : server.status.running
        ? [`Port ${server.status.port}${server.last ? ` · mail ${relativeTime(server.last.at)}` : ""}`, "ok"]
        : ["Not running", "warn"];
    const [hookStatus, hookState] = v.hook.keySet ? lastText(v.hook.last, "Waiting for mail") : ["Off", "off" as TileState];
    return [
      { id: "worker", icon: "inbox", name: "Cloudflare Email Routing", about: "Free; needs the domain's DNS on Cloudflare.", on: worker.secretSet, status: workerStatus, state: workerState, open: () => openWorker() },
      { id: "server", icon: "monitor", name: "This server", about: "Needs a public IP address with port 25 open.", on: server.settings.receive, status: serverStatus, state: serverState, open: () => openServer() },
      {
        id: "fetch",
        icon: "download",
        name: "Mailboxes elsewhere (IMAP)",
        about: "Fetches from a hosting provider, Gmail, Outlook, …",
        on: fetchOn.length > 0,
        status: fetchOn.length ? `${fetchOn.length} mailbox${fetchOn.length === 1 ? "" : "es"}${fetchErrors.length ? ` · ${fetchErrors.length} failing` : ""}` : "Off",
        state: fetchOn.length ? (fetchErrors.length ? "warn" : "ok") : "off",
        open: () => openFetch(),
      },
      { id: "hook", icon: "link", name: "Mail service webhook", about: "Mailgun, SendGrid, Postmark, …", on: v.hook.keySet, status: hookStatus, state: hookState, open: () => openHook() },
    ];
  }

  function render(): void {
    if (!view) return;
    const v = view;
    const parts = current === "receiving" ? receivingTab(v) : current === "sending" ? sendingTab(v) : current === "dns" ? dnsTab(v) : domainTab(v);
    content.replaceChildren(...parts);
    for (const [el, draw] of live) {
      if (el.isConnected) draw(v);
      else live.delete(el);
    }
  }

  const stateClass = (state: TileState): string => (state === "ok" ? "mail-ok" : state === "warn" ? "mail-warn" : "muted");
  const needDomainRow = (what: string): HTMLElement => valueRow(what, h("span", { class: "muted" }, "Set the domain first"), toolButton("Go to Domain", () => switchTo("domain")));

  function switchTo(id: string): void {
    current = id;
    strip.set(id);
    ctx.saveState({ tab: "mail", section: id });
    render();
  }

  function domainTab(v: MailAdmin): HTMLElement[] {
    return [
      panelSection("Domain", [
        panelHint("Email on your domain. Every account gets its own address; shared addresses go to accounts and groups."),
        valueRow("Mail domain", v.domain ? h("code", {}, v.domain) : h("span", { class: "muted" }, "Not set"), toolButton(v.domain ? "Change" : "Set domain", () => openDomain(), { primary: !v.domain })),
        v.domain ? null : panelHint("Set the domain first. Receiving, sending and the DNS records follow from it."),
      ]),
      v.domain ? addressesSection(v) : null,
    ].filter((b): b is HTMLElement => b !== null);
  }

  function receivingTab(v: MailAdmin): HTMLElement[] {
    if (!v.domain) return [panelSection("Receiving", [needDomainRow("Mail coming in")])];
    return [
      panelSection("Receiving", [
        panelHint(`Mail for ${v.domain} can come in any of these ways, side by side. Mail between the server's own addresses always stays here.`),
        ...ways(v).map((way) =>
          valueRow(
            way.name,
            h("span", { class: "mail-way-line" }, h("span", { class: stateClass(way.on ? way.state : "off") }, way.status), h("span", { class: "small muted" }, way.about)),
            toolButton(way.on ? "Manage" : "Set up", () => way.open()),
          ),
        ),
      ]),
    ];
  }

  function sendingTab(v: MailAdmin): HTMLElement[] {
    if (!v.domain) return [panelSection("Sending", [needDomainRow("Mail going out")])];
    const queue = v.sending.queue;
    const failing = queue.items.filter((i) => i.status === "failed").length;
    const sendingName = v.sending.mode === "direct" ? "This server" : v.sending.mode === "relay" ? (v.smtp?.cloudflare ? "Cloudflare" : (v.smtp?.host ?? "SMTP")) : "On this server only";
    const tone: TileState = v.sending.mode === "off" ? "off" : failing || queue.waiting ? "warn" : "ok";
    return [
      panelSection("Sending", [
        panelHint("Mail to other domains leaves this way. Mail between the server's own addresses stays on the server."),
        valueRow("Mail leaves through", h("span", { class: stateClass(tone) }, sendingName), toolButton("Set up", () => openSending())),
        queue.waiting ? valueRow("Waiting to go", `${queue.waiting} message${queue.waiting === 1 ? "" : "s"}${failing ? `, ${failing} not sent` : ""}`) : null,
      ]),
    ];
  }

  function dnsTab(v: MailAdmin): HTMLElement[] {
    if (!v.domain) return [panelSection("DNS records", [needDomainRow("Records")])];
    return [
      panelSection("DNS records", [
        panelHint("Mail servers look up these records to deliver mail to you and to trust mail from you. Check them after you change how mail comes in or goes out."),
        valueRow("Records", "MX · SPF · DKIM", toolButton("Check", () => openDns())),
      ]),
    ];
  }

  function needDomain(): boolean {
    if (view?.domain) return true;
    ctx.toast.error("Set the mail domain first.");
    return false;
  }

  // ---- Domain ---------------------------------------------------------------
  const openDomain = sharedDialog(ctx, "mail-domain", editDomain);
  const openWorker = sharedDialog(ctx, "mail-worker", workerDialog);
  const openServer = sharedDialog(ctx, "mail-server", serverDialog);
  const openFetch = sharedDialog(ctx, "mail-mailboxes", fetchDialog);
  const openHook = sharedDialog(ctx, "mail-hook", hookDialog);
  const openSending = sharedDialog(ctx, "mail-sending", sendingDialog);
  const openDns = sharedDialog(ctx, "mail-dns", dnsDialog);
  const openAddress = sharedDialog<AdminAddress | null>(ctx, "mail-address", addressDialog, (address) => ({ id: address?.id ?? null }), ({ id }) => (id === null ? null : view?.addresses.find((one) => one.id === id)));

  async function editDomain(): Promise<void> {
    const v = view;
    if (!v) return;
    const value = await promptDialog({
      title: v.domain ? "Change the mail domain" : "Set the mail domain",
      label: "Domain",
      value: v.domain ?? v.suggestedDomain ?? "",
      placeholder: "example.com",
      confirmLabel: "Save",
      within: ctx.root,
      validate: (text) => (/^[a-z0-9-]+(\.[a-z0-9-]+)+$/i.test(text.trim()) ? null : "Enter a domain such as example.com"),
    });
    if (!value) return;
    await call(() => ctx.api.put<MailAdmin>("/api/mail/admin/domain", { domain: value.trim() }), "Every account now has an address on this domain.");
  }

  // ---- Receiving: the ways (each opens its own dialog) ----------------------
  function workerDialog(): void {
    const v = view;
    if (!v) return;
    const lastBox = h("div", {});
    const drawLast = (current: MailAdmin): void => {
      lastBox.replaceChildren(...[lastLine(current.inbound.last, "mail")].filter((p): p is HTMLElement => p !== null));
    };
    drawLast(v);
    const secretHost = stepBody();
    const showSecret = (secret: string | null): void => {
      secretHost.replaceChildren(
        secret
          ? h("div", { class: "mail-secret" }, codeValue(secret, { copyLabel: "Copy secret" }), hint("Shown once: paste it into the Worker now."))
          : hint(v.inbound.secretSet ? "A secret is set." : "Make a secret for the Worker."),
        h("button", { class: "btn btn-sm", type: "button", onClick: () => void newSecret() }, v.inbound.secretSet || secret ? "Make a new secret" : "Make a secret"),
      );
    };
    const newSecret = async (): Promise<void> => {
      if (v.inbound.secretSet) {
        const ok = await confirmDialog({ title: "Make a new secret", message: "Mail stops arriving until the Worker has the new secret.", confirmLabel: "Make a new secret", within: ctx.root });
        if (!ok) return;
      }
      try {
        const { secret } = await ctx.api.post<{ secret: string }>("/api/mail/admin/inbound/secret");
        v.inbound.secretSet = true;
        showSecret(secret);
        render();
      } catch (error) {
        ctx.toast.error(apiErrorMessage(error));
      }
    };
    showSecret(null);
    const body = h(
      "div",
      { class: "mail-setup" },
      note(`Cloudflare Email Routing receives mail for ${v.domain} and a small Worker passes it to RAST. The domain's DNS must be on Cloudflare.`),
      h(
        "ol",
        { class: "mail-steps" },
        step(1, "Secret", secretHost),
        step(2, "Worker", stepBody(hint("Cloudflare → Workers & Pages → Create → Worker. Paste this code and deploy."), codeBlock(v.inbound.worker, "Copy code"))),
        step(
          3,
          "Variables",
          stepBody(
            hint("In the Worker's Settings → Variables and Secrets:"),
            h("div", { class: "mail-var" }, h("code", {}, "RAST_MAIL_URL"), v.inbound.url ? codeValue(v.inbound.url) : hint("Set public_url in rast.toml first.")),
            h("div", { class: "mail-var" }, h("code", {}, "RAST_MAIL_SECRET"), hint("the secret from step 1 (type: Secret)")),
          ),
        ),
        step(4, "Routing", stepBody(hint(`Cloudflare → ${v.domain} → Email → Email Routing → Routing rules: send the catch-all (or each address) to this Worker. Addresses with a rule of their own keep it.`))),
      ),
      lastBox,
    );
    modal({ title: "Cloudflare Email Routing", body, wide: true, within: ctx.root, actions: [{ label: "Done", variant: "primary", onClick: (c) => c() }] });
    keepLive(lastBox, drawLast);
  }

  // ---- Receiving: this server -----------------------------------------------
  function serverDialog(): void {
    const v = view;
    if (!v) return;
    const s = v.server.settings;
    const receive = switchControl({ label: "Take mail in on this server", checked: s.receive });
    const name = input({ value: s.hostname, placeholder: v.server.hostname || `mail.${v.domain}` });
    const port = input({ type: "number", value: String(s.port || 25), min: "1", max: "65535" });
    const bind = input({ value: s.bind, placeholder: "Every address" });
    const cert = input({ value: s.certPath, placeholder: "/etc/letsencrypt/live/…/fullchain.pem" });
    const key = input({ value: s.keyPath, placeholder: "/etc/letsencrypt/live/…/privkey.pem" });
    const statusBox = h("div", { class: "mail-server-status" });
    const showStatus = (current: MailAdmin): void => {
      const st = current.server.status;
      const parts: Array<HTMLElement | null> = [];
      if (current.server.settings.receive && st.running) parts.push(note(`Listening on port ${st.port}${st.tls ? " with STARTTLS" : ""}.`, "ok"));
      if (current.server.settings.receive && !st.running && st.detail) parts.push(note(st.detail, "warn"));
      if (st.detail.includes("CAP_NET_BIND_SERVICE")) {
        parts.push(
          current.server.helper
            ? h("div", { class: "mail-var" }, h("button", { class: "btn btn-sm", type: "button", onClick: () => void allowPort() }, "Allow ports below 1024"), hint("RAST restarts once."))
            : h("div", { class: "mail-step-body" }, hint("Run these as root on the server:"), codeBlock(current.server.allowCommands, "Copy commands")),
        );
      }
      parts.push(lastLine(current.server.last, "mail"));
      statusBox.replaceChildren(...parts.filter((p): p is HTMLElement => p !== null));
    };
    showStatus(v);
    const allowPort = async (): Promise<void> => {
      const ok = await confirmDialog({
        title: "Allow ports below 1024",
        message: "RAST gets the right to listen on ports such as 25 (a systemd drop-in) and restarts. Open windows reconnect by themselves.",
        confirmLabel: "Allow and restart",
        within: ctx.root,
      });
      if (!ok) return;
      try {
        await ctx.api.post("/api/mail/admin/server/port");
        ctx.toast.success("RAST is restarting with port 25 allowed.");
      } catch (error) {
        ctx.toast.error(apiErrorMessage(error));
      }
    };
    const advanced = h(
      "details",
      { class: "mail-advanced" },
      h("summary", { class: "small" }, "Address and certificate"),
      h("div", { class: "mail-form" }, field("Listen on", bind, "An IP address of this server; empty = all of them."), field("Certificate (PEM)", cert), field("Key (PEM)", key, "Empty: RAST makes a certificate for the server's name.")),
    );
    (advanced as HTMLDetailsElement).open = Boolean(s.certPath || s.bind);
    const body = h(
      "div",
      { class: "mail-setup" },
      note(`Other mail servers hand mail for ${v.domain} straight to RAST. This needs a public IP address, port 25 open to the internet (on a home connection: forward port 25 of the router to this server), and an MX record pointing at the server's name. DNS records lists them.`),
      receive.el,
      h("div", { class: "mail-form-pair" }, field("Server name", name, "Its A record holds the public IP."), field("Port", port, "25 for mail from the internet.")),
      advanced,
      statusBox,
    );
    modal({
      title: "Receive on this server",
      body,
      wide: true,
      within: ctx.root,
      actions: [
        {
          label: "Save",
          variant: "primary",
          keepOpen: true,
          onClick: async () => {
            const ok = await call(() =>
              ctx.api.put<MailAdmin>("/api/mail/admin/server", {
                hostname: name.value.trim(),
                receive: receive.input.checked,
                port: Number(port.value) || 25,
                bind: bind.value.trim(),
                certPath: cert.value.trim(),
                keyPath: key.value.trim(),
              }),
            );
            if (ok && view) {
              showStatus(view);
              ctx.toast.success(view.server.status.running ? "The mail server is running." : "Saved.");
            }
          },
        },
      ],
    });
    keepLive(statusBox, showStatus);
  }

  // ---- Receiving: IMAP ------------------------------------------------------
  function fetchDialog(): void {
    const v = view;
    if (!v) return;
    let close: () => void = () => undefined;
    const rowsFor = (current: MailAdmin): HTMLElement[] => current.fetch.map((f) => {
      const state = !f.enabled ? "Off" : f.lastError ? `Failing: ${f.lastError}` : f.lastOk ? `Checked ${relativeTime(f.lastOk)} · ${formatCount(f.fetched)} fetched` : "Not checked yet";
      return h(
        "div",
        { class: `mail-way is-${!f.enabled ? "off" : f.lastError ? "warn" : "ok"}` },
        h("span", { class: "mail-tile-icon" }, iconSvg("download", 18)),
        h("div", { class: "mail-way-text" }, h("strong", {}, `${f.username} · ${f.host}`), h("span", { class: "small muted" }, `${f.folder} → ${f.address ?? "the address each message was sent to"}`)),
        h("span", { class: "mail-way-status small", title: state }, state),
        h(
          "span",
          { class: "mail-row-actions" },
          h("button", { class: "btn btn-ghost btn-sm", type: "button", onClick: () => void checkNow(f) }, "Check now"),
          h("button", { class: "btn btn-ghost btn-sm", type: "button", onClick: () => { close(); fetchForm(f); } }, "Edit"),
          h("button", { class: "btn btn-ghost btn-sm mail-danger", type: "button", onClick: () => void removeFetch(f) }, "Delete"),
        ),
      );
    });
    const checkNow = async (f: FetchAccount): Promise<void> => {
      try {
        const after = await ctx.api.post<FetchAccount>(`/api/mail/admin/fetch/${f.id}/check`);
        if (after.lastError) ctx.toast.error(after.lastError);
        else ctx.toast.success(`Checked: ${formatCount(after.fetched - f.fetched)} new.`);
        await load();
      } catch (error) {
        ctx.toast.error(apiErrorMessage(error));
      }
    };
    const removeFetch = async (f: FetchAccount): Promise<void> => {
      const ok = await confirmDialog({ title: `Stop fetching from ${f.username}`, message: "Mail already fetched stays in Mail.", confirmLabel: "Delete", danger: true, within: ctx.root });
      if (!ok) return;
      await call(() => ctx.api.del<MailAdmin>(`/api/mail/admin/fetch/${f.id}`), "Mailbox removed.");
    };
    const listBox = h("div", {});
    const drawRows = (current: MailAdmin): void => {
      const rows = rowsFor(current);
      listBox.replaceChildren(rows.length ? h("div", { class: "mail-ways" }, ...rows) : note("No mailboxes yet."));
    };
    drawRows(v);
    const body = h(
      "div",
      { class: "mail-setup" },
      note("RAST signs in to these mailboxes every two minutes and brings their new mail here. Nothing changes in DNS."),
      listBox,
    );
    close = modal({
      title: "Mailboxes elsewhere",
      body,
      wide: true,
      within: ctx.root,
      actions: [
        { label: "Add mailbox", variant: "ghost", onClick: (c) => { c(); fetchForm(null); } },
        { label: "Done", variant: "primary", onClick: (c) => c() },
      ],
    });
    keepLive(listBox, drawRows);
  }

  function fetchForm(saved: FetchAccount | null): void {
    const v = view;
    if (!v) return;
    const preset = select(IMAP_PRESETS.map((p) => [p.id, p.label] as [string, string]), saved ? (IMAP_PRESETS.find((p) => p.host === saved.host)?.id ?? "other") : "gmail");
    const hostInput = input({ value: saved?.host ?? "imap.gmail.com", placeholder: "imap.example.com" });
    const port = input({ type: "number", value: String(saved?.port ?? 993), min: "1", max: "65535" });
    const security = select(SECURITY_OPTIONS, saved?.security ?? "tls");
    const user = input({ value: saved?.username ?? "", placeholder: "name@example.com" });
    const password = input({ type: "password", autocomplete: "new-password", placeholder: saved ? "Saved (leave empty to keep)" : "" });
    const folder = input({ value: saved?.folder ?? "INBOX" });
    const target = select<string>(
      [["", "The address each message was sent to"], ...v.addresses.filter((a) => a.enabled).map((a) => [String(a.id), a.address] as [string, string])],
      saved?.addressId ? String(saved.addressId) : "",
    );
    const keep = switchControl({ label: "Leave the mail in that mailbox too", checked: saved?.keepCopy ?? true });
    const existing = switchControl({ label: "Also bring the mail already there", checked: false });
    const enabled = switchControl({ label: "Fetch from this mailbox", checked: saved?.enabled ?? true });
    const presetHint = h("span", { class: "field-hint" }, IMAP_PRESETS.find((p) => p.id === preset.value)?.hint ?? "");
    preset.addEventListener("change", () => {
      const p = IMAP_PRESETS.find((x) => x.id === preset.value);
      if (!p) return;
      if (p.host) hostInput.value = p.host;
      port.value = String(p.port);
      security.value = p.security;
      presetHint.textContent = p.hint;
    });
    const result = h("div", { class: "small" });
    const payload = (): Record<string, unknown> => ({
      host: hostInput.value.trim(),
      port: Number(port.value) || 0,
      security: security.value,
      username: user.value.trim(),
      password: password.value,
      folder: folder.value.trim(),
      addressId: target.value ? Number(target.value) : null,
      keepCopy: keep.input.checked,
      enabled: enabled.input.checked,
      existing: existing.input.checked,
    });
    const body = h(
      "div",
      { class: "mail-form" },
      h("label", { class: "field" }, h("span", { class: "field-label" }, "Provider"), preset, presetHint),
      field("IMAP server", hostInput),
      h("div", { class: "mail-form-pair" }, field("Port", port), field("Security", security)),
      h("div", { class: "mail-form-pair" }, field("User name", user), field("Password", password)),
      h("div", { class: "mail-form-pair" }, field("Folder", folder), field("Put the mail in", target)),
      keep.el,
      saved ? null : existing.el,
      enabled.el,
      h("div", { class: "mail-test" }, h("button", { class: "btn btn-sm", type: "button", onClick: () => void test() }, "Test sign-in"), result),
    );
    const test = async (): Promise<void> => {
      result.textContent = "Signing in…";
      result.className = "small muted";
      try {
        const answer = await ctx.api.post<{ ok: boolean; detail: string }>("/api/mail/admin/fetch/test", { ...payload(), id: saved?.id ?? null });
        result.textContent = answer.ok ? `Works: ${answer.detail}.` : `Failed: ${answer.detail}`;
        result.className = answer.ok ? "small mail-ok" : "small mail-warn";
      } catch (error) {
        result.textContent = apiErrorMessage(error);
        result.className = "small mail-warn";
      }
    };
    modal({
      title: saved ? "Edit mailbox" : "Add a mailbox",
      body,
      within: ctx.root,
      actions: [
        {
          label: "Save",
          variant: "primary",
          keepOpen: true,
          onClick: async (close) => {
            const ok = saved
              ? await call(() => ctx.api.put<MailAdmin>(`/api/mail/admin/fetch/${saved.id}`, payload()), "Saved.")
              : await call(() => ctx.api.post<MailAdmin>("/api/mail/admin/fetch", payload()), "Mailbox added: RAST checks it now.");
            if (ok) {
              close();
              openFetch();
            }
          },
        },
      ],
    });
  }

  // ---- Receiving: webhook ---------------------------------------------------
  function hookDialog(): void {
    const v = view;
    if (!v) return;
    const lastBox = h("div", {});
    const drawLast = (current: MailAdmin): void => {
      lastBox.replaceChildren(...[lastLine(current.hook.last, "mail")].filter((p): p is HTMLElement => p !== null));
    };
    drawLast(v);
    const urlHost = stepBody();
    const showUrl = (url: string | null): void => {
      urlHost.replaceChildren(
        url
          ? h("div", { class: "mail-secret" }, codeValue(url, { copyLabel: "Copy address" }), hint("Shown once: give it to the mail service now. Mailgun: add /mime at the end."))
          : hint(v.hook.keySet ? "A webhook address is set." : "Make the address the service posts to."),
        h("button", { class: "btn btn-sm", type: "button", onClick: () => void newKey() }, v.hook.keySet || url ? "Make a new address" : "Make the address"),
      );
    };
    const newKey = async (): Promise<void> => {
      if (v.hook.keySet) {
        const ok = await confirmDialog({ title: "Make a new address", message: "The old address stops working.", confirmLabel: "Make a new address", within: ctx.root });
        if (!ok) return;
      }
      try {
        const { url } = await ctx.api.post<{ key: string; url: string | null }>("/api/mail/admin/hook/key");
        v.hook.keySet = true;
        showUrl(url ?? "Set public_url in rast.toml to see the address.");
        render();
      } catch (error) {
        ctx.toast.error(apiErrorMessage(error));
      }
    };
    showUrl(null);
    const body = h(
      "div",
      { class: "mail-setup" },
      note(`A mail service receives mail for ${v.domain} (its MX records) and posts each message to RAST.`),
      h(
        "ol",
        { class: "mail-steps" },
        step(1, "Webhook address", urlHost),
        step(
          2,
          "The service",
          stepBody(
            hint("Mailgun: Receiving → Create route → Forward to the address with /mime at the end."),
            hint('SendGrid: Settings → Inbound Parse → add the address and tick "POST the raw, full MIME message".'),
            hint('Postmark: the inbound stream\'s webhook, with "Include raw email content in JSON payload" on.'),
            hint("Anything else: POST the raw message (message/rfc822), adding ?to=address when the headers do not say."),
          ),
        ),
      ),
      lastBox,
    );
    modal({ title: "Mail service webhook", body, wide: true, within: ctx.root, actions: [{ label: "Done", variant: "primary", onClick: (c) => c() }] });
    keepLive(lastBox, drawLast);
  }

  // ---- Sending --------------------------------------------------------------
  function sendingDialog(): void {
    const v = view;
    if (!v || !needDomain()) return;
    const saved = v.smtp;
    type Mode = "cloudflare" | "smtp" | "direct";
    let mode: Mode = v.sending.mode === "direct" ? "direct" : saved && !saved.cloudflare ? "smtp" : "cloudflare";
    const token = input({ type: "password", autocomplete: "new-password", placeholder: saved?.cloudflare && saved.hasPassword ? "Saved (leave empty to keep)" : "API token" });
    const presetId = saved && !saved.cloudflare ? (SMTP_PRESETS.find((p) => p.host === saved.host)?.id ?? "other") : "gmail";
    const preset = select(SMTP_PRESETS.map((p) => [p.id, p.label] as [string, string]), presetId);
    const startPreset = SMTP_PRESETS.find((p) => p.id === presetId);
    const hostInput = input({ value: saved && !saved.cloudflare ? saved.host : (startPreset?.host ?? ""), placeholder: "smtp.example.com" });
    const port = input({ type: "number", value: String(saved && !saved.cloudflare ? saved.port : (startPreset?.port ?? 587)), min: "1", max: "65535" });
    const security = select(SECURITY_OPTIONS, saved && !saved.cloudflare ? saved.security : (startPreset?.security ?? "starttls"));
    const user = input({ value: saved && !saved.cloudflare ? saved.username : (startPreset?.user ?? "") });
    const password = input({ type: "password", autocomplete: "new-password", placeholder: saved && !saved.cloudflare && saved.hasPassword ? "Saved (leave empty to keep)" : "" });
    const presetHint = h("span", { class: "field-hint" }, startPreset?.hint ?? "");
    preset.addEventListener("change", () => {
      const p = SMTP_PRESETS.find((x) => x.id === preset.value);
      if (!p) return;
      hostInput.value = p.host;
      port.value = String(p.port);
      security.value = p.security;
      if (p.user) user.value = p.user;
      presetHint.textContent = p.hint;
    });
    const serverName = input({ value: v.server.settings.hostname, placeholder: v.server.hostname });
    const dkimBox = h("div", { class: "mail-step-body" });
    const showDkim = (current: MailAdmin): void => {
      dkimBox.replaceChildren(
        current.dkim ? hint(`DKIM key ${current.dkim.selector}, made ${relativeTime(current.dkim.createdAt)}. Its DNS record is under DNS records.`) : hint("A DKIM key is made when you save."),
      );
      if (current.dkim) dkimBox.append(h("button", { class: "btn btn-sm", type: "button", onClick: () => void newDkim() }, "Make a new key"));
    };
    showDkim(v);
    const newDkim = async (): Promise<void> => {
      const ok = await confirmDialog({ title: "Make a new DKIM key", message: "Mail is signed with the new key at once: publish its DNS record right away.", confirmLabel: "Make a new key", within: ctx.root });
      if (ok && (await call(() => ctx.api.post<MailAdmin>("/api/mail/admin/dkim"), "New DKIM key made.")) && view) showDkim(view);
    };
    const testTo = input({ type: "email", placeholder: "Send a test to… (optional)" });
    const result = h("div", { class: "small" });
    const cloudflare = h(
      "div",
      { class: "mail-form" },
      note(`Onboard ${v.domain} in Cloudflare → Email Service → Email Sending, then make an API token that may send email ("Email Sending: Edit"). Sending to anyone needs Workers Paid.`),
      field("API token", token),
    );
    const other = h(
      "div",
      { class: "mail-form" },
      h("label", { class: "field" }, h("span", { class: "field-label" }, "Service"), preset, presetHint),
      field("Server", hostInput),
      h("div", { class: "mail-form-pair" }, field("Port", port), field("Security", security)),
      h("div", { class: "mail-form-pair" }, field("User name", user), field("Password", password)),
    );
    const direct = h(
      "div",
      { class: "mail-form" },
      note("RAST hands each message straight to the recipient's mail servers, signed with the domain's DKIM key. This needs outgoing port 25 (many home and cloud networks block it: Test checks), a PTR record for the IP address, and SPF, DKIM and DMARC records."),
      field("Server name", serverName, "What RAST greets other servers with; its PTR record should name it."),
      dkimBox,
    );
    const sections: Record<Mode, HTMLElement> = { cloudflare, smtp: other, direct };
    const showMode = (value: Mode): void => {
      for (const [key, el] of Object.entries(sections)) el.hidden = key !== value;
    };
    const switcher = segmented<Mode>({
      items: [
        { value: "cloudflare", label: "Cloudflare" },
        { value: "smtp", label: "SMTP service" },
        { value: "direct", label: "This server" },
      ],
      value: mode,
      ariaLabel: "How mail leaves",
      onChange: (value) => {
        mode = value;
        showMode(value);
      },
    });
    showMode(mode);
    const queueBox = h("div", {});
    const showQueue = (current: MailAdmin): void => {
      const items = current.sending.queue.items;
      if (!items.length) {
        queueBox.replaceChildren();
        return;
      }
      queueBox.replaceChildren(
        h("strong", { class: "small" }, "On the way"),
        h(
          "div",
          { class: "mail-queue" },
          ...items.map((item) =>
            h(
              "div",
              { class: `mail-queue-row is-${item.status}` },
              h("div", { class: "mail-way-text" }, h("strong", { class: "small" }, item.subject || "(no subject)"), h("span", { class: "small muted" }, `to ${item.recipients.join(", ")}`)),
              h(
                "span",
                { class: "small mail-queue-state", title: item.detail },
                item.status === "failed" ? `Not sent: ${item.detail}` : item.attempts ? `Try ${item.attempts + 1} ${relativeTime(item.nextAt)}: ${item.detail}` : "Sending now",
              ),
              item.status === "queued"
                ? h(
                    "span",
                    { class: "mail-row-actions" },
                    h("button", { class: "btn btn-ghost btn-sm", type: "button", onClick: () => void queueAct(item, "now") }, "Try now"),
                    h("button", { class: "btn btn-ghost btn-sm mail-danger", type: "button", onClick: () => void queueAct(item, "cancel") }, "Stop"),
                  )
                : null,
            ),
          ),
        ),
      );
    };
    const queueAct = async (item: QueueItem, action: "now" | "cancel"): Promise<void> => {
      if (await call(() => ctx.api.post<MailAdmin>(`/api/mail/admin/queue/${item.id}/${action}`)) && view) showQueue(view);
    };
    showQueue(v);
    const test = async (): Promise<void> => {
      result.textContent = "Testing…";
      result.className = "small muted";
      try {
        const answer = await ctx.api.post<{ ok: boolean; detail: string }>("/api/mail/admin/sending/test", { to: testTo.value.trim() || null });
        result.textContent = answer.ok ? `Works: ${answer.detail}.` : `Failed: ${answer.detail}`;
        result.className = answer.ok ? "small mail-ok" : "small mail-warn";
      } catch (error) {
        result.textContent = apiErrorMessage(error);
        result.className = "small mail-warn";
      }
    };
    const testButton = h("button", { class: "btn btn-sm", type: "button", disabled: v.sending.mode === "off", onClick: () => void test() }, "Test") as HTMLButtonElement;
    const body = h(
      "div",
      { class: "mail-setup" },
      note(`Mail between ${v.domain} addresses stays on this server. Mail to other domains leaves this way, and waits in a queue (tried again for up to three days) when the other side is busy.`),
      switcher.el,
      cloudflare,
      other,
      direct,
      h("div", { class: "mail-test" }, testTo, testButton),
      result,
      queueBox,
    );
    const save = async (): Promise<boolean> => {
      if (mode === "cloudflare") {
        if (!token.value && !(saved?.cloudflare && saved.hasPassword)) {
          ctx.toast.error("Paste the API token.");
          return false;
        }
        return call(() => ctx.api.put<MailAdmin>("/api/mail/admin/smtp", { ...v.cloudflareSmtp, password: token.value }), "Saved.");
      }
      if (mode === "smtp") {
        return call(
          () => ctx.api.put<MailAdmin>("/api/mail/admin/smtp", { host: hostInput.value.trim(), port: Number(port.value) || 0, security: security.value, username: user.value.trim(), password: password.value }),
          "Saved.",
        );
      }
      const current = view?.server.settings ?? v.server.settings;
      if (serverName.value.trim() !== current.hostname) {
        const ok = await call(() => ctx.api.put<MailAdmin>("/api/mail/admin/server", { ...current, hostname: serverName.value.trim() }));
        if (!ok) return false;
      }
      return call(() => ctx.api.put<MailAdmin>("/api/mail/admin/sending", { mode: "direct" }), "Saved: mail leaves straight from this server.");
    };
    const actionsList: Parameters<typeof modal>[0]["actions"] = [];
    if (v.sending.mode !== "off") {
      actionsList.push({
        label: "Turn off",
        variant: "ghost",
        keepOpen: true,
        onClick: async (close) => {
          if (await call(() => ctx.api.put<MailAdmin>("/api/mail/admin/sending", { mode: "off" }), "Mail to other domains is off.")) close();
        },
      });
    }
    actionsList.push({
      label: "Save",
      variant: "primary",
      keepOpen: true,
      onClick: async () => {
        if (!(await save()) || !view) return;
        testButton.disabled = false;
        showDkim(view);
        showQueue(view);
        await test();
      },
    });
    modal({ title: "Sending mail", body, wide: true, within: ctx.root, actions: actionsList });
    keepLive(queueBox, showQueue);
  }

  // ---- DNS records ----------------------------------------------------------
  function dnsDialog(): void {
    if (!needDomain()) return;
    const table = h("div", { class: "mail-dns" }, h("span", { class: "spinner" }));
    const check = async (): Promise<void> => {
      table.replaceChildren(h("span", { class: "spinner" }));
      try {
        const answer = await ctx.api.get<{ domain: string; hostname: string; resolver: boolean; records: DnsRecord[] }>("/api/mail/admin/dns");
        const label: Record<DnsRecord["state"], string> = { ok: "OK", missing: "Missing", different: "Check", info: "Info" };
        table.replaceChildren(
          ...(answer.resolver ? [] : [note("RAST cannot reach a DNS server, so nothing was checked.", "warn")]),
          ...answer.records.map((r) =>
            h(
              "div",
              { class: `mail-dns-row is-${r.state}` },
              h("span", { class: `mail-dns-state is-${r.state}` }, r.state === "ok" ? iconSvg("check", 14) : r.state === "info" ? iconSvg("info", 14) : iconSvg("warning", 14), label[r.state]),
              h(
                "div",
                { class: "mail-dns-main" },
                h("div", { class: "mail-dns-head" }, h("span", { class: "mail-dns-kind" }, r.kind), h("code", {}, r.name), h("span", { class: "small muted" }, r.purpose)),
                r.value.includes(" ") && !r.value.startsWith("v=") && r.kind !== "MX" ? hint(r.value) : codeValue(r.value),
                r.found.length ? hint(`Now: ${r.found.join(" · ")}`) : null,
                r.note ? note(r.note, "warn") : null,
              ),
            ),
          ),
        );
      } catch (error) {
        table.replaceChildren(note(apiErrorMessage(error), "warn"));
      }
    };
    void check();
    const body = h("div", { class: "mail-setup" }, note("The records the ways you chose need, and what DNS holds now. Changes can take a while to show."), table);
    modal({
      title: "DNS records",
      body,
      wide: true,
      within: ctx.root,
      actions: [
        { label: "Check again", variant: "ghost", keepOpen: true, onClick: () => void check() },
        { label: "Done", variant: "primary", onClick: (c) => c() },
      ],
    });
  }

  // ---- Addresses ------------------------------------------------------------
  function addressesSection(v: MailAdmin): HTMLElement {
    const rows = v.addresses.map((a) => {
      const holder =
        a.kind === "personal"
          ? a.user
            ? h("span", { class: "small" }, a.user.username ?? "")
            : h("span", { class: "small mail-warn" }, "Account gone")
          : a.members.length
            ? h("span", { class: "mail-members" }, ...a.members.map((m) => h("span", { class: "mail-member" }, iconSvg(m.kind === "group" ? "users" : "user", 12), m.name)))
            : h("span", { class: "small muted" }, "Nobody yet");
      const toggle = switchControl({
        label: a.enabled ? "On" : "Off",
        checked: a.enabled,
        onChange: (on) => void call(() => ctx.api.put<MailAdmin>(`/api/mail/admin/addresses/${a.id}`, { enabled: on })),
      });
      const removable = a.kind === "shared" || !a.user;
      return h(
        "tr",
        {},
        h("td", {}, h("span", { class: "mail-address" }, iconSvg(a.kind === "shared" ? "users" : "user", 15), h("strong", {}, a.address)), a.displayName ? h("div", { class: "small muted" }, a.displayName) : null),
        h("td", {}, holder),
        h("td", { class: "small muted num" }, formatCount(a.messages)),
        h("td", {}, toggle.el),
        h(
          "td",
          { class: "mail-row-actions" },
          h("button", { class: "btn btn-ghost btn-sm", type: "button", onClick: () => openAddress(a) }, "Edit"),
          removable ? h("button", { class: "btn btn-ghost btn-sm mail-danger", type: "button", onClick: () => void removeAddress(a) }, "Delete") : null,
        ),
      );
    });
    return panelSection("Addresses", [
      panelHint("Every account has its own address. Shared addresses deliver to the accounts and groups you choose."),
      toolbar(toolButton("Shared address", () => openAddress(null), { icon: "plus", primary: true })),
      rows.length
        ? h(
            "div",
            { class: "syn-table-wrap" },
            h(
              "table",
              { class: "syn-table mail-table" },
              h("thead", {}, h("tr", {}, h("th", {}, "Address"), h("th", {}, "Held by"), h("th", {}, "Messages"), h("th", {}, "On"), h("th", {}, ""))),
              h("tbody", {}, ...rows),
            ),
          )
        : emptyList("No addresses yet."),
    ]);
  }

  async function addressDialog(address: AdminAddress | null): Promise<void> {
    const v = view;
    if (!v) return;
    const shared = !address || address.kind === "shared";
    const local = input({ placeholder: "dev" });
    const name = input({ value: address?.displayName ?? "", placeholder: shared ? "Dev Team" : "The account's name", spellcheck: true });
    const chosen = new Set((address?.members ?? []).map((m) => `${m.kind}:${m.id}`));
    const list = h("div", { class: "mail-pick" }, h("span", { class: "spinner" }));
    const body = h(
      "div",
      { class: "mail-form" },
      address
        ? h("p", {}, h("strong", {}, address.address))
        : h("label", { class: "field" }, h("span", { class: "field-label" }, "Address"), h("span", { class: "mail-local" }, local, h("span", { class: "muted" }, `@${v.domain}`))),
      field("Name on mail", name),
      shared ? h("div", { class: "field" }, h("span", { class: "field-label" }, "Held by"), list) : null,
    );
    if (shared) {
      void (async () => {
        try {
          const [groups, users] = await Promise.all([
            ctx.api.get<Page<GroupSummary>>("/api/groups", { page: 1, perPage: 200 }),
            ctx.api.get<Page<User>>("/api/users", { page: 1, perPage: 200 }),
          ]);
          const item = (kind: "group" | "user", id: number, label: string, detail: string): HTMLElement => {
            const key = `${kind}:${id}`;
            const box = h("input", { type: "checkbox", checked: chosen.has(key) }) as HTMLInputElement;
            box.addEventListener("change", () => (box.checked ? chosen.add(key) : chosen.delete(key)));
            return h("label", { class: "mail-pick-item" }, box, iconSvg(kind === "group" ? "users" : "user", 14), h("span", {}, label), h("span", { class: "small faint" }, detail));
          };
          list.replaceChildren(
            ...groups.items.map((g) => item("group", g.id, g.name, `${g.memberCount} member${g.memberCount === 1 ? "" : "s"}`)),
            ...users.items.filter((u) => u.active).map((u) => item("user", u.id, u.displayName || u.username, u.username)),
          );
        } catch (error) {
          list.replaceChildren(h("span", { class: "small mail-warn" }, apiErrorMessage(error)));
        }
      })();
    }
    const members = (): Array<{ kind: string; id: number }> =>
      [...chosen].map((key) => {
        const [kind, id] = key.split(":");
        return { kind: kind ?? "user", id: Number(id) };
      });
    modal({
      title: address ? "Edit address" : "New shared address",
      body,
      within: ctx.root,
      actions: [
        {
          label: address ? "Save" : "Create",
          variant: "primary",
          keepOpen: true,
          onClick: async (close) => {
            const ok = address
              ? await call(() => ctx.api.put<MailAdmin>(`/api/mail/admin/addresses/${address.id}`, { displayName: name.value, ...(shared ? { members: members() } : {}) }), "Saved.")
              : await call(() => ctx.api.post<MailAdmin>("/api/mail/admin/addresses", { localPart: local.value.trim(), displayName: name.value, members: members() }), "Address created.");
            if (ok) close();
          },
        },
      ],
    });
    (address ? name : local).focus();
  }

  async function removeAddress(address: AdminAddress): Promise<void> {
    const ok = await confirmDialog({
      title: `Delete ${address.address}`,
      message: `The address and its ${formatCount(address.messages)} message${address.messages === 1 ? "" : "s"} are deleted for good.`,
      confirmLabel: "Delete",
      danger: true,
      requireTyped: address.messages > 0 ? address.address : undefined,
      within: ctx.root,
    });
    if (ok) await call(() => ctx.api.del<MailAdmin>(`/api/mail/admin/addresses/${address.id}`), "Address deleted.");
  }

  await load();
  // Live: settings changed by another administrator, the queue, mail coming
  // in, mailboxes fetched elsewhere, the mail server, renamed accounts and
  // groups (address members).
  const realtime = getRealtime(ctx.events);
  const refresh = debounceTask(() => void load(true), 300);
  const stops = [
    realtime.on("mail.admin", () => refresh.run()),
    realtime.on("mail.changed", () => refresh.run()),
    realtime.on("user.changed", () => refresh.run()),
    realtime.on("group.changed", () => refresh.run()),
    realtime.onResync(() => refresh.run()),
  ];
  return () => {
    disposed = true;
    refresh.cancel();
    for (const stop of stops) stop();
    live.clear();
  };
}
