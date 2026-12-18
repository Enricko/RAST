// Control Panel → Alerts, the tabs RAST Pro brings: Channels (Discord,
// Telegram, WhatsApp, Slack, Teams, Google Chat, email, webhooks), Live
// status (one chat message RAST Pro edits as often as every 10 seconds), Uptime (this
// server going down and coming back, websites and ports) and History.
//
// RAST Pro does the sending and checks its license: this page only shows
// what it answers at /api/pro/uptime. Without RAST Pro, or before a license
// opens RAST Uptime & Alerts, each tab says how to get it.

import "./alerts-pro.css";
import { ApiError, apiErrorMessage } from "../../core/api";
import { badge, banner, codeValue, skeletonBlock, type Tone } from "../../core/components";
import { errorState, h } from "../../core/dom";
import { formatDateTime, formatDuration, relativeTime } from "../../core/format";
import { iconSvg } from "../../core/icons";
import { confirmDialog } from "../../core/ui";
import type { TabRenderContext } from "./common";
import { applyBar, checkOption, emptyList, expandRow, hint, numberField, panelSection, toolButton, toolbar, valueRow } from "./panel";

const API = "/api/pro/uptime";
const REFRESH_MS = 10_000;
const PRO_APP = "pro";
const PRO_PACKAGE = "rast-pro";
/** RAST Pro's window says so when its licenses change. */
const LICENSES_CHANGED = "rast-pro:licenses";

export type ProTab = "channels" | "live" | "uptime" | "history";

interface Status {
  open: boolean;
  state: "copy_locked" | "waiting" | "open" | "no_license";
  kept: boolean;
  until: string | null;
  daysLeft: number | null;
  endsSoon: boolean;
  serverId: string | null;
  version: string;
  trialUrl: string;
  name: string;
  about: string;
  includes: string[];
}

type Kind = "rast" | "discord" | "telegram" | "slack" | "teams" | "googlechat" | "whatsapp" | "email" | "webhook";
type Provider = "fonnte" | "meta" | "callmebot" | "waha";
type Security = "starttls" | "tls" | "none";

interface Events {
  server: boolean;
  monitors: boolean;
  rules: boolean;
}

interface Channel {
  id: string;
  name: string;
  kind: Kind;
  kindLabel: string;
  enabled: boolean;
  target: string;
  targetHidden: boolean;
  chatId: string;
  provider: Provider;
  to: string;
  account: string;
  from: string;
  template: string;
  language: string;
  security: Security;
  mention: string;
  events: Events;
  live: boolean;
  canEdit: boolean;
  hasSecret: boolean;
  secretHint: string;
}

interface Delivery {
  at: number;
  ok: boolean;
  error: string | null;
}

interface LiveCard {
  messageId: string;
  postedAt: number;
  updatedAt: number;
  error: string | null;
  /** Discord with a bot token: why the channel could not be read. */
  watchError?: string | null;
}

interface Monitor {
  id: string;
  name: string;
  kind: "http" | "tcp";
  scope: "app" | "server";
  target: string;
  intervalSecs: number;
  paused: boolean;
  status: "up" | "down" | "paused" | "pending" | string;
  lastCheckedAt: number | null;
  lastLatencyMs: number | null;
  lastStatusCode: number | null;
  lastError: string | null;
  downSince: number | null;
  uptimePct: number | null;
  avgLatencyMs: number | null;
}

interface Incident {
  id: string;
  sourceKind: string;
  sourceName: string;
  event: string;
  severity: "error" | "warning" | "success" | string;
  title: string;
  detail: string;
  startedAt: number;
  resolvedAt: number | null;
  durationSecs: number | null;
}

interface ServerConfig {
  name: string;
  alertOnShutdown: boolean;
  alertOnRecovery: boolean;
  outageThresholdSecs: number;
  heartbeatUrl: string;
  heartbeatIntervalSecs: number;
  memThresholdPct: number | null;
  diskThresholdPct: number | null;
  cpuThresholdPct: number | null;
  utcOffsetMins: number;
}

interface Overview {
  server: {
    config: ServerConfig;
    lastAliveAt: number | null;
    lastRecoveredAt: number | null;
    lastDowntimeSecs: number | null;
    lastHeartbeatOkAt: number | null;
    lastHeartbeatError: string | null;
  };
  monitors: Monitor[];
  channels: Channel[];
  incidents: Incident[];
  /** `intervalSecs` from RAST Pro 0.8.0; its previews said `intervalMins`. */
  live?: { config: { enabled: boolean; intervalSecs?: number; intervalMins?: number }; cards: Record<string, LiveCard>; channels: string[] };
  deliveries?: Record<string, Delivery>;
  kinds?: Array<{ kind: Kind; label: string; canEdit: boolean }>;
  publicUrl?: string | null;
  rastAlerts?: boolean;
}

/** What each platform asks for, in the order the window shows it. */
const PLATFORMS: Array<{ kind: Kind; label: string; icon: string; blurb: string }> = [
  { kind: "discord", label: "Discord", icon: "send", blurb: "A channel's webhook. Colored cards, and a live status card." },
  { kind: "telegram", label: "Telegram", icon: "send", blurb: "Your own bot, in a chat or a group. A live status card too." },
  { kind: "whatsapp", label: "WhatsApp", icon: "smartphone", blurb: "Through Fonnte, the WhatsApp Cloud API, CallMeBot or your own WAHA." },
  { kind: "slack", label: "Slack", icon: "send", blurb: "An incoming webhook of a Slack app." },
  { kind: "teams", label: "Microsoft Teams", icon: "send", blurb: "A Teams workflow that posts what a webhook gets." },
  { kind: "googlechat", label: "Google Chat", icon: "send", blurb: "A webhook of a Google Chat space." },
  { kind: "email", label: "Email", icon: "mail", blurb: "Through any mail server (SMTP), such as Gmail or your host's." },
  { kind: "webhook", label: "Webhook", icon: "link", blurb: "JSON to your own address, for anything else." },
];

const PROVIDERS: Array<{ value: Provider; label: string; hint: string }> = [
  { value: "fonnte", label: "Fonnte", hint: "Connect a WhatsApp number at fonnte.com, then copy its token from Device." },
  { value: "meta", label: "WhatsApp Cloud API (Meta)", hint: "From developers.facebook.com → your app → WhatsApp → API Setup: the phone number ID and an access token." },
  { value: "callmebot", label: "CallMeBot", hint: "Free, to your own number: send “I allow callmebot to send me messages” to its bot, and it answers with your API key." },
  { value: "waha", label: "WAHA (your own server)", hint: "WhatsApp HTTP API running on a server of yours: its address, session and API key." },
];

const OFFSETS = [-720, -660, -600, -570, -540, -480, -420, -360, -300, -240, -210, -180, -120, -60, 0, 60, 120, 180, 210, 240, 270, 300, 330, 345, 360, 390, 420, 480, 525, 540, 570, 600, 630, 660, 720, 765, 780, 840];

const MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/** "2027-12-16" → "16 Dec 2027" */
function day(iso: string | null): string {
  const match = /^(\d{4})-(\d{2})-(\d{2})$/.exec(iso ?? "");
  return match ? `${Number(match[3])} ${MONTHS[Number(match[2]) - 1]} ${match[1]}` : (iso ?? "");
}

/** 420 → "UTC+7", -210 → "UTC−3:30" */
function zoneName(mins: number): string {
  if (mins === 0) return "UTC";
  const abs = Math.abs(mins);
  const hours = Math.floor(abs / 60);
  const rest = abs % 60;
  return `UTC${mins < 0 ? "−" : "+"}${hours}${rest ? `:${String(rest).padStart(2, "0")}` : ""}`;
}

const secs = (unix: number | null | undefined): number | null => (unix ? unix * 1000 : null);

function ago(unix: number | null | undefined): HTMLElement | string {
  const ms = secs(unix);
  return ms ? h("span", { title: formatDateTime(ms) }, relativeTime(ms)) : "never";
}

function textField(label: string, input: HTMLElement, options: { top?: boolean; note?: string | Node } = {}): HTMLElement {
  return h(
    "label",
    { class: `syn-field${options.top || options.note ? " is-top apro-field" : ""}` },
    h("span", { class: "syn-field-label" }, label),
    h("span", { class: "syn-field-control apro-control" }, input, options.note ? h("span", { class: "syn-hint apro-note" }, options.note) : null),
  );
}

function textInput(value: string, placeholder = "", type = "text"): HTMLInputElement {
  return h("input", { class: "input", type, value, placeholder, spellcheck: false, autocomplete: type === "password" ? "new-password" : "off" }) as HTMLInputElement;
}

function selectInput<T extends string>(choices: Array<{ value: T; label: string }>, value: T): HTMLSelectElement {
  return h("select", { class: "input" }, ...choices.map((choice) => h("option", { value: choice.value, selected: choice.value === value }, choice.label))) as HTMLSelectElement;
}

function deliveryLine(delivery: Delivery | undefined): HTMLElement | null {
  if (!delivery) return null;
  return h(
    "span",
    { class: "apro-delivery" },
    badge(delivery.ok ? "Sent" : "Failed", delivery.ok ? "ok" : "error"),
    " ",
    ago(delivery.at),
    delivery.error ? h("span", { class: "apro-error" }, `: ${delivery.error}`) : null,
  );
}

function monitorTone(status: string): Tone {
  return status === "up" ? "ok" : status === "down" ? "error" : "neutral";
}

function monitorWord(status: string): string {
  return status === "up" ? "Up" : status === "down" ? "Down" : status === "paused" ? "Paused" : "Waiting";
}

/** Draws one of RAST Pro's tabs in `content`, and keeps it current. */
export function renderAlertsPro(tab: TabRenderContext, which: ProTab, content: HTMLElement): () => void {
  const { ctx } = tab;
  let status: Status | null = null;
  let overview: Overview | null = null;
  let failed: { code: number; message: string } | null = null;
  let disposed = false;
  /** Something typed and not saved yet: live updates leave the page as it is. */
  let holding = false;
  let shownKey = "";
  /** Rows open in the lists, by id; "new" while a channel is being added. */
  const open = new Set<string>();
  let adding: Kind | null = null;

  content.replaceChildren(h("div", { class: "apro-loading", ariaBusy: true }, skeletonBlock(2), skeletonBlock(4)));

  async function load(force = false): Promise<void> {
    try {
      const next = await ctx.api.get<Status>(`${API}/status`);
      if (disposed) return;
      status = next;
      failed = null;
      overview = next.open ? await ctx.api.get<Overview>(`${API}/overview`) : null;
    } catch (error) {
      if (disposed) return;
      const code = error instanceof ApiError ? error.status : 0;
      // RAST Pro starting again: what is shown stays.
      if (overview && code !== 404 && code !== 403) return;
      failed = { code, message: apiErrorMessage(error) };
      status = code === 404 ? null : status;
      overview = null;
    }
    if (disposed) return;
    draw(force);
  }

  /** `force`: also over what someone is typing (after their own save). */
  function draw(force = false): void {
    if (holding && !force) return;
    const key = JSON.stringify([status, overview, failed, adding, [...open]]);
    if (key === shownKey && !force) return;
    shownKey = key;
    holding = false;
    const page = pageOf();
    content.replaceChildren(...page);
  }

  function pageOf(): Node[] {
    if (failed?.code === 404 || (!status && failed)) {
      if (failed.code === 404) {
        return [
          gatePage("bell", "Chat alerts come with RAST Pro", [
            "RAST Pro sends this server's alerts to Discord, Telegram, WhatsApp, Slack, Teams, Google Chat and email, keeps a live status card in your chat, and tells you when the server goes down and comes back.",
            "Install it from App Center, then come back to this tab.",
          ], primaryButton("Install RAST Pro", installPro)),
        ];
      }
      return [errorState("RAST Pro did not answer", failed.message || "It is asked again in a moment.", () => void load(true))];
    }
    if (!status) return [h("div", { class: "apro-loading", ariaBusy: true }, skeletonBlock(2), skeletonBlock(4))];
    if (status.state === "copy_locked") {
      return [gatePage("shieldAlert", "RAST Pro locked itself", ["Its files on this server changed after it was installed. Install it again from App Center, and these tabs open again."], primaryButton("Install RAST Pro again", installPro))];
    }
    if (status.state === "waiting") {
      return [gatePage("clock", "Waiting for this server's ID", ["RAST Pro asks RAST which server this is, to check its licenses. This takes a moment after it starts."])];
    }
    if (!status.open) return [lockPage(status)];
    if (!overview) return [h("div", { class: "apro-loading", ariaBusy: true }, skeletonBlock(2), skeletonBlock(4))];
    if (!overview.kinds || !overview.live) {
      return [
        gatePage("download", "Update RAST Pro for these tabs", [
          `RAST Pro ${status.version} sends alerts from RAST Deploy's window. The next version brings chat channels, WhatsApp, the live status card and these tabs.`,
        ], primaryButton("Open App Center", installPro)),
      ];
    }
    const top: Node[] = [];
    const line = licenseLine(status);
    if (line) top.push(banner({ kind: "warn", title: line.title, message: line.text, action: h("button", { class: "btn btn-sm", type: "button", onClick: openLicenses }, "Renew") }));
    switch (which) {
      case "channels":
        return [...top, ...channelsPage(overview)];
      case "live":
        return [...top, ...livePage(overview)];
      case "uptime":
        return [...top, ...uptimePage(overview)];
      default:
        return [...top, ...historyPage(overview)];
    }
  }

  // ------------------------------------------------------------ the gate

  const installPro = (): void => ctx.openApp("packages", { package: PRO_PACKAGE });
  const openLicenses = (): void => ctx.openApp(PRO_APP, { tab: "licenses", add: true });

  function primaryButton(label: string, onClick: () => void): HTMLElement {
    return h("button", { class: "btn btn-primary", type: "button", onClick }, label);
  }

  function gatePage(icon: string, title: string, lines: string[], ...actions: HTMLElement[]): HTMLElement {
    return h(
      "div",
      { class: "apro-gate" },
      h("span", { class: "apro-gate-icon", ariaHidden: true }, iconSvg(icon, 26)),
      h("h2", { class: "apro-gate-title" }, title),
      ...lines.map((text) => h("p", { class: "apro-gate-text" }, text)),
      actions.length ? h("div", { class: "apro-gate-actions" }, ...actions) : null,
    );
  }

  function lockPage(info: Status): HTMLElement {
    const trial = h(
      "a",
      { class: "btn", href: info.trialUrl, target: "_blank", rel: "noopener noreferrer", title: "Opens runrast.com in a new tab" },
      "Ask for a 14-day trial",
      iconSvg("external", 14),
    );
    return h(
      "div",
      { class: "apro-gate" },
      h("span", { class: "apro-gate-icon", ariaHidden: true }, iconSvg("lock", 26)),
      h("h2", { class: "apro-gate-title" }, info.name || "RAST Uptime & Alerts"),
      h("p", { class: "apro-gate-text" }, info.about),
      h("ul", { class: "apro-gate-list" }, ...info.includes.slice(0, 3).map((text) => h("li", {}, iconSvg("check", 15), h("span", {}, text)))),
      h("p", { class: "apro-gate-keep" }, "A RAST Pro license opens these tabs on this server. The Rules tab works without one."),
      info.serverId ? h("div", { class: "apro-gate-server" }, h("span", {}, "This server's ID"), codeValue(info.serverId, { copyLabel: "Copy server ID" })) : null,
      h("div", { class: "apro-gate-actions" }, primaryButton("Add a license", openLicenses), trial),
    );
  }

  function licenseLine(info: Status): { title: string; text: string } | null {
    if (info.kept) return { title: `Your license ended ${day(info.until)}.`, text: `Alerts keep going out on RAST Pro ${info.version}. A renewal brings the versions after it.` };
    if (!info.endsSoon || info.daysLeft === null) return null;
    const left = info.daysLeft <= 0 ? "today" : info.daysLeft === 1 ? "tomorrow" : `in ${info.daysLeft} days`;
    return { title: `Your license ends ${left}${info.until ? `, on ${day(info.until)}` : ""}.`, text: "Renew it to keep these tabs and the alerts they send." };
  }

  // ------------------------------------------------------------ calls

  /** Runs a change; the page shows RAST Pro's answer. */
  async function change(run: () => Promise<Overview | { ok: boolean }>, done?: string): Promise<boolean> {
    try {
      const answer = await run();
      if ("channels" in answer) overview = answer;
      if (done) ctx.toast.success(done);
      if (!disposed) draw(true);
      return true;
    } catch (error) {
      ctx.toast.error(apiErrorMessage(error));
      return false;
    }
  }

  // ------------------------------------------------------------ Channels

  function channelsPage(ov: Overview): Node[] {
    const deliveries = ov.deliveries ?? {};
    const chats = ov.channels.filter((c) => c.kind !== "rast");
    const bell = ov.channels.find((c) => c.kind === "rast");
    const add = toolButton("Add a channel", () => {
      adding = adding ? null : "discord";
      draw(true);
    }, { icon: "plus", primary: !adding });
    const rows = chats.map((channel) =>
      expandRow({
        icon: iconSvg(PLATFORMS.find((p) => p.kind === channel.kind)?.icon ?? "send", 18),
        title: [channel.name, " ", channel.enabled ? badge(channel.kindLabel, "info") : badge("Off", "neutral")],
        subtitle: [
          channelSummary(channel),
          deliveries[channel.id] ? h("span", { class: "apro-sep" }, " · ") : "",
          deliveryLine(deliveries[channel.id]) ?? "",
        ],
        open: open.has(channel.id),
        onToggle: (isOpen) => (isOpen ? open.add(channel.id) : open.delete(channel.id)),
        detail: () => channelEditor(channel),
      }),
    );
    const list = rows.length ? h("div", { class: "syn-list", role: "list" }, ...rows) : emptyList("No chat channels yet. Add one to get alerts in Discord, Telegram, WhatsApp or your inbox.");
    const sections: Node[] = [];
    if (adding) sections.push(panelSection("New channel", [newChannelEditor()]));
    sections.push(
      panelSection("Where alerts go", [toolbar(add), list], {
        aside: h("span", { class: "small muted" }, `${chats.filter((c) => c.enabled).length} of ${chats.length} on`),
      }),
    );
    if (bell) sections.push(panelSection("On this server", [bellEditor(bell, deliveries[bell.id])]));
    sections.push(
      hint(
        ov.rastAlerts
          ? "Every channel gets the alerts it is set to: this server going down and coming back, websites and ports, and the rules of the Rules tab (disks, CPU, memory, containers)."
          : "Every channel gets the alerts it is set to: this server going down and coming back, and websites and ports. Update RAST to send the rules of the Rules tab here too.",
      ),
    );
    return sections;
  }

  function channelSummary(channel: Channel): string {
    switch (channel.kind) {
      case "telegram":
        return `Chat ${channel.chatId}`;
      case "whatsapp":
        return `${PROVIDERS.find((p) => p.value === channel.provider)?.label ?? "WhatsApp"} → ${channel.to.split("\n").join(", ")}`;
      case "email":
        return `${channel.to.split("\n").join(", ")} via ${channel.target}`;
      default:
        return channel.target;
    }
  }

  function bellEditor(bell: Channel, delivery: Delivery | undefined): HTMLElement {
    const on = checkOption({ label: "Ring the bell of RAST's administrators", hint: "A notification on this server's desktop, for this server and for websites and ports. The rules of the Rules tab ring it by themselves.", checked: bell.enabled });
    const server = checkOption({ label: "This server goes down and comes back", checked: bell.events.server });
    const monitors = checkOption({ label: "Websites and ports", checked: bell.events.monitors });
    const save = (): void =>
      void change(() =>
        ctx.api.patch<Overview>(`${API}/channels/${encodeURIComponent(bell.id)}`, {
          enabled: on.input.checked,
          events: { server: server.input.checked, monitors: monitors.input.checked, rules: bell.events.rules },
        }),
      );
    for (const option of [on, server, monitors]) option.input.addEventListener("change", save);
    return h("div", {}, on.el, h("div", { class: "syn-indent" }, server.el, monitors.el), delivery ? hint(deliveryLine(delivery) ?? "") : null);
  }

  function newChannelEditor(): HTMLElement {
    const kind = adding ?? "discord";
    const picker = h(
      "div",
      { class: "apro-platforms", role: "radiogroup", ariaLabel: "Platform" },
      ...PLATFORMS.map((platform) =>
        h(
          "label",
          { class: `apro-platform${platform.kind === kind ? " is-on" : ""}` },
          h("input", {
            type: "radio",
            name: "apro-platform",
            class: "syn-radio",
            checked: platform.kind === kind,
            onChange: () => {
              adding = platform.kind;
              draw(true);
            },
          }),
          h("span", { class: "apro-platform-text" }, h("span", { class: "apro-platform-name" }, platform.label), h("span", { class: "syn-hint" }, platform.blurb)),
        ),
      ),
    );
    return h("div", {}, picker, h("div", { class: "apro-divider" }), channelEditor(null, kind));
  }

  /** The form of one channel; `channel` null for a new one of `kind`. */
  function channelEditor(channel: Channel | null, newKind: Kind = "discord"): HTMLElement {
    const kind = channel?.kind ?? newKind;
    const platform = PLATFORMS.find((p) => p.kind === kind);
    const kept = (what: string): string => (channel?.hasSecret ? `Kept (${channel.secretHint}). Type a new ${what} to change it.` : "");
    const keptAddress = channel?.targetHidden ? `Kept: ${channel.target}. Paste a new one to change it.` : "";

    const name = textInput(channel?.name ?? platform?.label ?? "Alerts", "Alerts");
    const enabled = checkOption({ label: "Send alerts here", checked: channel?.enabled ?? true });
    const target = textInput(channel?.targetHidden ? "" : (channel?.target ?? ""), keptAddress || "https://…", "url");
    const secret = textInput("", "", "password");
    const chatId = textInput(channel?.chatId ?? "", "-1001234567890");
    const to = h("textarea", { class: "input syn-textarea", rows: 2, spellcheck: false }, channel?.to ?? "") as HTMLTextAreaElement;
    const account = textInput(channel?.account ?? "");
    const from = textInput(channel?.from ?? "", "alerts@example.com", "email");
    const template = textInput(channel?.template ?? "", "server_alert");
    const language = textInput(channel?.language ?? "", "en_US");
    const mention = textInput(channel?.mention ?? "", "@here");
    let provider: Provider = channel?.provider ?? "fonnte";
    const security = selectInput<Security>(
      [
        { value: "starttls", label: "STARTTLS (port 587)" },
        { value: "tls", label: "TLS (port 465)" },
        { value: "none", label: "None (port 25)" },
      ],
      channel?.security ?? "starttls",
    );
    const clearSecret = checkOption({ label: kind === "discord" ? "Forget the bot token" : "Forget the secret" });
    const events = {
      server: checkOption({ label: "This server goes down and comes back", checked: channel?.events.server ?? true }),
      monitors: checkOption({ label: "Websites and ports go down and come back", checked: channel?.events.monitors ?? true }),
      rules: checkOption({ label: "The rules of the Rules tab (disks, CPU, memory, containers)", checked: channel?.events.rules ?? true }),
    };
    const canLive = kind === "discord" || kind === "telegram";
    const live = checkOption({ label: "Keep a live status card here", hint: "One message that RAST Pro keeps up to date, as often as every 10 seconds. Turn it on in the Live status tab.", checked: channel?.live ?? false });
    const result = h("div", { role: "status" });

    const fields: Node[] = [textField("Name", name)];
    /** WhatsApp's fields, which change with the service it goes through. */
    const body = h("div", {});
    switch (kind) {
      case "discord":
        fields.push(
          textField("Webhook URL", target, { note: "In Discord: the channel's settings → Integrations → Webhooks → New Webhook → Copy Webhook URL." }),
          textField("Mention", mention, { note: "Optional: @here, @everyone or a role as <@&role ID>, for alerts that are down or failing." }),
        );
        secret.placeholder = kept("token") || "Optional";
        fields.push(
          textField("Bot token", secret, {
            note: "Optional: keeps the live status card below every message, also the ones people write. A webhook only posts, so RAST Pro reads the channel with a bot. At discord.com/developers/applications: New Application → Bot → Reset Token, and copy the token here. Then OAuth2 → URL Generator: tick bot, then View Channels and Read Message History, and open the link to add the bot to your server.",
          }),
        );
        if (channel?.hasSecret) fields.push(clearSecret.el);
        break;
      case "telegram":
        secret.placeholder = kept("token") || "123456789:AA…";
        fields.push(
          textField("Bot token", secret, { note: "Make a bot with @BotFather and copy its token." }),
          textField("Chat ID", chatId, { note: "Add the bot to your group, or send it a message. Then open api.telegram.org/bot<token>/getUpdates: the chat ID is the number after \"chat\":{\"id\":." }),
        );
        break;
      case "slack":
        fields.push(textField("Webhook URL", target, { note: "At api.slack.com/apps: your app → Incoming Webhooks → Add New Webhook to Workspace." }));
        break;
      case "teams":
        fields.push(
          textField("Workflow URL", target, { note: "In Teams: the channel's … menu → Workflows → “Post to a channel when a webhook request is received”, then copy its URL. Older Office 365 connector URLs work too." }),
        );
        break;
      case "googlechat":
        fields.push(textField("Webhook URL", target, { note: "In Google Chat: the space's name → Apps & integrations → Webhooks → Add webhooks, then copy its URL." }));
        break;
      case "webhook":
        secret.placeholder = kept("secret") || "Optional";
        fields.push(
          textField("URL", target, { note: "RAST Pro posts JSON for each alert: its event, severity, title, detail, server and time." }),
          textField("Bearer secret", secret, { note: "Sent as Authorization: Bearer …, when set." }),
        );
        if (channel?.hasSecret) fields.push(clearSecret.el);
        break;
      case "whatsapp":
        body.append(...whatsappFields());
        fields.push(body);
        break;
      case "email":
        secret.placeholder = kept("password") || "";
        target.type = "text";
        target.placeholder = "smtp.gmail.com:587";
        fields.push(
          textField("Mail server", target),
          textField("Security", security),
          textField("Username", account),
          textField("Password", secret, { note: "For Gmail, an app password from your Google account's Security page." }),
          textField("From", from),
          textField("Send to", to, { top: true, note: "One address per line, up to 10." }),
        );
        break;
      default:
        break;
    }

    function whatsappFields(): Node[] {
      const out: Node[] = [];
      const info = PROVIDERS.find((p) => p.value === provider) ?? PROVIDERS[0]!;
      const pick = selectInput<Provider>(PROVIDERS, provider);
      pick.addEventListener("change", () => {
        provider = pick.value as Provider;
        holding = true;
        body.replaceChildren(...whatsappFields());
      });
      out.push(textField("Send through", pick, { note: info.hint }));
      to.placeholder = provider === "callmebot" ? "6281234567890" : "6281234567890\n6289876543210";
      const numbers = textField(provider === "callmebot" ? "Your number" : "Send to", to, {
        top: true,
        note: provider === "callmebot" ? "With its country code, the number that got the API key." : "With the country code (62…, not 0…), one per line, up to 10. A group ID ending in @g.us works too.",
      });
      if (provider === "fonnte") {
        secret.placeholder = kept("token") || "";
        out.push(textField("Token", secret), numbers);
      } else if (provider === "meta") {
        secret.placeholder = kept("token") || "";
        account.placeholder = "123456789012345";
        out.push(
          textField("Phone number ID", account),
          textField("Access token", secret),
          numbers,
          textField("Template", template, { note: "Optional. Without one, WhatsApp delivers only within 24 hours of the person's last message. An approved template with two body parameters (title, detail) delivers any time." }),
          textField("Language", language, { note: "The template's language code, such as en_US or id." }),
        );
      } else if (provider === "callmebot") {
        secret.placeholder = kept("API key") || "";
        out.push(textField("API key", secret), numbers);
      } else {
        secret.placeholder = kept("key") || "Optional";
        target.placeholder = "https://waha.example.com";
        account.placeholder = "default";
        out.push(textField("Address", target), textField("Session", account), textField("API key", secret), numbers);
      }
      return out;
    }


    const read = (): Record<string, unknown> => {
      const input: Record<string, unknown> = {
        name: name.value.trim(),
        kind,
        enabled: enabled.input.checked,
        events: { server: events.server.input.checked, monitors: events.monitors.input.checked, rules: events.rules.input.checked },
        live: canLive && live.input.checked,
      };
      if (["discord", "slack", "teams", "googlechat", "webhook", "email"].includes(kind) || (kind === "whatsapp" && provider === "waha")) input.target = target.value.trim();
      if (secret.value.trim()) input.secret = secret.value.trim();
      if ((kind === "webhook" || kind === "discord") && clearSecret.input.checked) input.clearSecret = true;
      if (kind === "telegram") input.chatId = chatId.value.trim();
      if (kind === "whatsapp" || kind === "email") input.to = to.value;
      if (kind === "whatsapp") {
        input.provider = provider;
        input.account = account.value.trim();
        input.template = template.value.trim();
        input.language = language.value.trim();
      }
      if (kind === "email") {
        input.account = account.value.trim();
        input.from = from.value.trim();
        input.security = security.value;
      }
      if (kind === "discord") input.mention = mention.value.trim();
      return input;
    };

    const busy = (button: HTMLButtonElement, on: boolean): void => {
      button.disabled = on;
      button.classList.toggle("is-busy", on);
    };
    const save = h("button", { class: "btn btn-primary btn-sm", type: "button" }, channel ? "Save" : "Add channel") as HTMLButtonElement;
    save.addEventListener("click", () => {
      busy(save, true);
      void change(
        () => (channel ? ctx.api.patch<Overview>(`${API}/channels/${encodeURIComponent(channel.id)}`, read()) : ctx.api.post<Overview>(`${API}/channels`, read())),
        channel ? "Channel saved" : "Channel added",
      ).then((ok) => {
        busy(save, false);
        if (ok && !channel) {
          adding = null;
          draw(true);
        }
      });
    });
    const test = h("button", { class: "btn btn-sm", type: "button" }, iconSvg("send", 14), "Send a test") as HTMLButtonElement;
    test.addEventListener("click", () => {
      busy(test, true);
      result.replaceChildren();
      ctx.api
        .post<{ ok: boolean }>(`${API}/channels/try`, { ...read(), id: channel?.id })
        .then(() => {
          result.replaceChildren(hint(badge("Sent", "ok"), " A test alert went out. Check that it arrived."));
        })
        .catch((error: unknown) => {
          result.replaceChildren(hint(badge("Failed", "error"), " ", apiErrorMessage(error)));
        })
        .finally(() => busy(test, false));
    });
    const remove = channel
      ? (h("button", {
          class: "btn btn-sm btn-ghost apro-remove",
          type: "button",
          onClick: () =>
            void confirmDialog({ title: `Remove ${channel.name}?`, message: "Alerts stop going there, and its live status card leaves the chat. The alerts already sent stay.", confirmLabel: "Remove", danger: true, within: ctx.root }).then((yes) => {
              if (!yes) return;
              open.delete(channel.id);
              void change(() => ctx.api.del<Overview>(`${API}/channels/${encodeURIComponent(channel.id)}`), "Channel removed");
            }),
        }, "Remove") as HTMLButtonElement)
      : null;
    const cancel = channel
      ? null
      : (h("button", {
          class: "btn btn-sm btn-ghost",
          type: "button",
          onClick: () => {
            adding = null;
            draw(true);
          },
        }, "Cancel") as HTMLButtonElement);

    const form = h(
      "div",
      { class: "apro-editor" },
      channel ? enabled.el : null,
      ...fields,
      h("div", { class: "apro-subhead" }, "Send"),
      events.server.el,
      events.monitors.el,
      events.rules.el,
      canLive ? live.el : null,
      result,
      h("div", { class: "apro-actions" }, save, test, cancel, h("span", { class: "apro-grow" }), remove),
    );
    form.addEventListener("input", () => (holding = true));
    form.addEventListener("change", () => (holding = true));
    return form;
  }

  // ------------------------------------------------------------ Live status

  function livePage(ov: Overview): Node[] {
    const live = ov.live!;
    const cards = live.cards;
    const editable = ov.channels.filter((c) => c.canEdit);
    const on = checkOption({
      label: "Keep a live status card in chat",
      hint: "A picture in Discord or Telegram that RAST Pro keeps up to date: whether this server is up, its uptime, CPU, memory and disk, your websites and ports with their last checks, and the alerts on now. Each chat has one card: it moves below each alert RAST Pro sends there (below every message with a Discord bot token), and the old one is taken away. Every alert stays in the chat. Turning this off takes the cards away.",
    });
    const current = live.config.intervalSecs ?? (live.config.intervalMins ?? 1) * 60;
    const choices = [10, 15, 30, 60, 120, 300];
    if (!choices.includes(current)) choices.push(current);
    choices.sort((a, b) => a - b);
    const everySelect = selectInput(
      choices.map((secs) => ({ value: String(secs), label: secs < 60 ? `${secs} seconds` : secs % 60 ? `${Math.floor(secs / 60)} min ${secs % 60} s` : secs === 60 ? "1 minute" : `${secs / 60} minutes` })),
      String(current),
    );
    const every = {
      el: textField("Edit it every", everySelect),
      input: everySelect,
      setDisabled: (off: boolean) => {
        everySelect.disabled = off;
        every.el.classList.toggle("is-disabled", off);
      },
    };
    const read = () => ({ enabled: on.input.checked, intervalSecs: Number(everySelect.value) });
    let baseline = "";
    const bar = applyBar({
      onReset: () => draw(true),
      onApply: async () => {
        await change(() => ctx.api.put<Overview>(`${API}/live`, read()), on.input.checked ? "The live card is on" : "The live card is off");
      },
    });
    on.input.checked = live.config.enabled;
    baseline = JSON.stringify(read());
    const changed = (): void => {
      every.setDisabled(!on.input.checked);
      const dirty = JSON.stringify(read()) !== baseline;
      holding = dirty;
      bar.setDirty(dirty);
    };
    on.input.addEventListener("change", changed);
    every.input.addEventListener("change", changed);
    every.setDisabled(!on.input.checked);

    const rows = editable.map((channel) => {
      const card = cards[channel.id];
      const pick = checkOption({ label: `${channel.name} (${channel.kindLabel})`, checked: channel.live });
      pick.input.disabled = !channel.enabled;
      pick.input.addEventListener("change", () => void change(() => ctx.api.patch<Overview>(`${API}/channels/${encodeURIComponent(channel.id)}`, { live: pick.input.checked })));
      let state: Node;
      if (!channel.enabled) state = hint("This channel is off.");
      else if (!channel.live) state = hint("No card here.");
      else if (card?.error) state = hint(badge("Failed", "error"), " ", card.error);
      else if (card?.messageId) {
        const placement =
          channel.kind === "discord" && channel.hasSecret
            ? card.watchError
              ? hint(badge("Bot", "error"), " ", card.watchError)
              : hint("Stays below every message: the bot reads the channel.")
            : channel.kind === "discord"
              ? hint("Moves below RAST Pro's alerts. To keep it below every message, also the ones people write, add a bot token to this channel.")
              : hint("Moves below RAST Pro's alerts.");
        state = h("div", {}, hint(badge("Live", "ok"), " Posted ", ago(card.postedAt), ", edited ", ago(card.updatedAt)), placement);
      }
      else state = hint(live.config.enabled ? "The card is posted at the next update." : "The card is posted when the live card is on.");
      return h("div", { class: "apro-live-row" }, pick.el, h("div", { class: "syn-indent" }, state));
    });
    const refresh = toolButton("Update the cards now", () => void change(() => ctx.api.post<Overview>(`${API}/live/refresh`, {}), "The cards are up to date"), { icon: "refresh", disabled: !live.config.enabled });
    // Messages people write push the card up: this brings it back down.
    const repost = toolButton("Move to the bottom", () => void change(() => ctx.api.post<Overview>(`${API}/live/repost`, {}), "The cards are at the bottom of their chats"), {
      icon: "send",
      disabled: !live.config.enabled,
    });
    return [
      panelSection("Live status card", [on.el, h("div", { class: "syn-indent" }, every.el)]),
      panelSection(
        "Where it is",
        editable.length
          ? [...rows, toolbar(refresh, repost)]
          : [
              emptyList("The live card goes to Discord and Telegram channels."),
              toolbar(toolButton("Add a channel", () => tab.open?.("alerts", "channels"), { icon: "plus" })),
            ],
      ),
      hint("Pin the card in your channel to keep it at hand. When this server shuts down, the card turns grey and says when it was last seen."),
      h("div", { class: "syn-spacer" }),
      bar.el,
    ];
  }

  // ------------------------------------------------------------ Uptime

  function uptimePage(ov: Overview): Node[] {
    const cfg = ov.server.config;
    const name = textInput(cfg.name);
    const shutdown = checkOption({ label: "Tell me when this server shuts down", hint: "Right away, when RAST stops: a restart, an update or a shutdown.", checked: cfg.alertOnShutdown });
    const recovery = checkOption({ label: "Tell me when it is back", hint: "With how long it was gone, also after a power cut or a crash.", checked: cfg.alertOnRecovery });
    const outage = numberField({ label: "A gap counts as an outage after", value: cfg.outageThresholdSecs, min: 15, max: 3600, unit: "seconds" });
    const zone = selectInput(
      OFFSETS.map((mins) => ({ value: String(mins), label: zoneName(mins) })),
      String(OFFSETS.includes(cfg.utcOffsetMins) ? cfg.utcOffsetMins : 0),
    );
    const here = -new Date().getTimezoneOffset();
    const useHere = OFFSETS.includes(here)
      ? h("button", {
          class: "btn btn-sm btn-ghost",
          type: "button",
          onClick: () => {
            zone.value = String(here);
            changed();
          },
        }, `Use this computer's (${zoneName(here)})`)
      : null;
    const heartbeat = textInput(cfg.heartbeatUrl, "https://hc-ping.com/…", "url");
    const heartbeatEvery = numberField({ label: "Call it every", value: cfg.heartbeatIntervalSecs, min: 30, max: 3600, unit: "seconds" });
    const thresholds = {
      cpu: numberField({ label: "CPU over", value: cfg.cpuThresholdPct ?? 0, min: 0, max: 100, unit: "% (0: never)" }),
      mem: numberField({ label: "Memory over", value: cfg.memThresholdPct ?? 0, min: 0, max: 99, unit: "% (0: never)" }),
      disk: numberField({ label: "Disk / over", value: cfg.diskThresholdPct ?? 0, min: 0, max: 99, unit: "% (0: never)" }),
    };
    const pct = (value: number): number | null => (value > 0 ? value : null);
    const read = (): ServerConfig => ({
      ...cfg,
      name: name.value.trim(),
      alertOnShutdown: shutdown.input.checked,
      alertOnRecovery: recovery.input.checked,
      outageThresholdSecs: outage.value(),
      heartbeatUrl: heartbeat.value.trim(),
      heartbeatIntervalSecs: heartbeatEvery.value(),
      utcOffsetMins: Number(zone.value),
      ...(ov.rastAlerts ? {} : { cpuThresholdPct: pct(thresholds.cpu.value()), memThresholdPct: pct(thresholds.mem.value()), diskThresholdPct: pct(thresholds.disk.value()) }),
    });
    const baseline = JSON.stringify(read());
    const bar = applyBar({
      onReset: () => draw(true),
      onApply: async () => {
        await change(async () => {
          await ctx.api.put(`${API}/server`, read());
          return ctx.api.get<Overview>(`${API}/overview`);
        }, "Saved");
      },
    });
    const changed = (): void => {
      const dirty = JSON.stringify(read()) !== baseline;
      holding = dirty;
      bar.setDirty(dirty);
    };
    const serverTest = (kind: "shutdown" | "recovered"): void => {
      ctx.api
        .post<{ results: Array<{ channelId: string; ok: boolean; error?: string }> }>(`${API}/server/test`, { kind })
        .then(({ results }) => {
          const failed = results.filter((r) => !r.ok);
          const nameOf = (id: string): string => ov.channels.find((c) => c.id === id)?.name ?? id;
          if (!results.length) ctx.toast.error("No channel is on. Turn one on in the Channels tab.");
          else if (failed.length) ctx.toast.error(failed.map((r) => `${nameOf(r.channelId)}: ${r.error ?? "failed"}`).join(" · "));
          else ctx.toast.success(`A test went to ${results.length === 1 ? nameOf(results[0]!.channelId) : `${results.length} channels`}. Check that it arrived.`);
          void load(true);
        })
        .catch((error: unknown) => ctx.toast.error(apiErrorMessage(error)));
    };
    const testShutdown = toolButton("Test the shutdown alert", () => serverTest("shutdown"), { icon: "send" });
    const testBack = toolButton("Test the back-online alert", () => serverTest("recovered"), { icon: "send" });

    const heartbeatState = cfg.heartbeatUrl
      ? ov.server.lastHeartbeatError
        ? hint(badge("Failed", "error"), " ", ov.server.lastHeartbeatError)
        : ov.server.lastHeartbeatOkAt
          ? hint(badge("Answered", "ok"), " ", ago(ov.server.lastHeartbeatOkAt))
          : null
      : null;
    const serverSection = panelSection("This server", [
      textField("Name in alerts", name),
      shutdown.el,
      recovery.el,
      h("div", { class: "syn-indent" }, outage.el),
      textField("Times shown in", zone, { note: useHere ?? undefined }),
      ov.server.lastRecoveredAt ? valueRow("Last back", h("span", {}, ago(ov.server.lastRecoveredAt), ov.server.lastDowntimeSecs ? ` after ${formatDuration(ov.server.lastDowntimeSecs)} away` : "")) : null,
      toolbar(testShutdown, testBack),
    ]);
    const heartbeatSection = panelSection("When the whole server is off", [
      hint("A shut-down server tells nobody. A heartbeat service does: RAST Pro calls its address every few seconds, and the service tells you when the calls stop. Healthchecks.io, Better Stack and Uptime Kuma (Push) offer one."),
      textField("Heartbeat address", heartbeat),
      heartbeatEvery.el,
      heartbeatState,
    ]);
    const thresholdSection = ov.rastAlerts
      ? null
      : panelSection("Disk, CPU and memory", [hint("This RAST keeps its own rules apart. Update RAST to use the Rules tab for these."), thresholds.cpu.el, thresholds.mem.el, thresholds.disk.el]);
    for (const section of [serverSection, heartbeatSection, thresholdSection]) {
      section?.addEventListener("input", changed);
      section?.addEventListener("change", changed);
    }
    return [serverSection, heartbeatSection, thresholdSection, monitorsSection(ov), h("div", { class: "syn-spacer" }), bar.el].filter((node): node is HTMLElement => Boolean(node));
  }

  function monitorsSection(ov: Overview): HTMLElement {
    const rows = ov.monitors.map((monitor) =>
      expandRow({
        icon: iconSvg(monitor.kind === "tcp" ? "network" : "browser", 18),
        title: [monitor.name, " ", badge(monitorWord(monitor.status), monitorTone(monitor.status))],
        subtitle: [
          monitor.target,
          monitor.uptimePct != null ? ` · ${monitor.uptimePct}% up` : "",
          monitor.avgLatencyMs != null ? ` · ${monitor.avgLatencyMs} ms` : "",
        ],
        open: open.has(monitor.id),
        onToggle: (isOpen) => (isOpen ? open.add(monitor.id) : open.delete(monitor.id)),
        detail: () => monitorDetail(monitor),
      }),
    );
    const add = toolButton("Add a website or port", () => {
      open.add("new-monitor");
      draw(true);
    }, { icon: "plus" });
    return panelSection("Websites and ports", [
      open.has("new-monitor") ? newMonitorForm() : toolbar(add),
      rows.length ? h("div", { class: "syn-list", role: "list" }, ...rows) : emptyList("Nothing is watched yet. Add a website or a port, and RAST Pro checks it every minute."),
      hint("RAST Deploy watches its web apps here too."),
    ]);
  }

  function monitorDetail(monitor: Monitor): HTMLElement {
    const id = encodeURIComponent(monitor.id);
    return h(
      "div",
      { class: "apro-editor" },
      valueRow("Checked", h("span", {}, ago(monitor.lastCheckedAt), ` · every ${formatDuration(monitor.intervalSecs)}`)),
      monitor.lastStatusCode ? valueRow("Answer", String(monitor.lastStatusCode)) : null,
      monitor.downSince ? valueRow("Down since", h("span", {}, ago(monitor.downSince))) : null,
      monitor.lastError ? valueRow("Last error", monitor.lastError) : null,
      h(
        "div",
        { class: "apro-actions" },
        toolButton("Check now", () => void change(() => ctx.api.post<Overview>(`${API}/monitors/${id}/check`, {})), { icon: "refresh" }),
        toolButton(monitor.paused ? "Resume" : "Pause", () => void change(() => ctx.api.patch<Overview>(`${API}/monitors/${id}`, { paused: !monitor.paused })), { icon: monitor.paused ? "play" : "pause" }),
        h("span", { class: "apro-grow" }),
        h("button", {
          class: "btn btn-sm btn-ghost apro-remove",
          type: "button",
          onClick: () =>
            void confirmDialog({ title: `Stop watching ${monitor.name}?`, message: "Its checks and its history here go.", confirmLabel: "Remove", danger: true, within: ctx.root }).then((yes) => {
              if (!yes) return;
              open.delete(monitor.id);
              void change(() => ctx.api.del<Overview>(`${API}/monitors/${id}`), "Removed");
            }),
        }, "Remove"),
      ),
    );
  }

  function newMonitorForm(): HTMLElement {
    let kind: "http" | "tcp" = "http";
    const name = textInput("", "My website");
    const target = textInput("", "https://example.com/health", "url");
    const keyword = textInput("", "Optional");
    const every = numberField({ label: "Check every", value: 60, min: 15, max: 3600, unit: "seconds" });
    const kindSelect = selectInput<"http" | "tcp">(
      [
        { value: "http", label: "A website (HTTP or HTTPS)" },
        { value: "tcp", label: "A port (host:port)" },
      ],
      kind,
    );
    const keywordField = textField("Must contain", keyword, { note: "A word the page shows when it works." });
    kindSelect.addEventListener("change", () => {
      kind = kindSelect.value as "http" | "tcp";
      target.type = kind === "http" ? "url" : "text";
      target.placeholder = kind === "http" ? "https://example.com/health" : "db.example.com:5432";
      keywordField.hidden = kind !== "http";
    });
    const save = toolButton("Add", () => {
      void change(
        () =>
          ctx.api.post<Overview>(`${API}/monitors`, {
            name: name.value.trim(),
            kind,
            target: target.value.trim(),
            intervalSecs: every.value(),
            keyword: kind === "http" ? keyword.value.trim() : "",
          }),
        "Watching it now",
      ).then((ok) => {
        if (ok) {
          open.delete("new-monitor");
          draw(true);
        }
      });
    }, { primary: true });
    const cancel = toolButton("Cancel", () => {
      open.delete("new-monitor");
      draw(true);
    });
    const form = h("div", { class: "apro-editor" }, textField("What", kindSelect), textField("Name", name), textField("Address", target), keywordField, every.el, h("div", { class: "apro-actions" }, save, cancel));
    form.addEventListener("input", () => (holding = true));
    return form;
  }

  // ------------------------------------------------------------ History

  function historyPage(ov: Overview): Node[] {
    const items = [...ov.incidents].sort((a, b) => b.startedAt - a.startedAt);
    const clear = toolButton(
      "Clear the history",
      () =>
        void confirmDialog({ title: "Clear the history?", message: "Every alert listed here goes. Alerts on now stay on.", confirmLabel: "Clear", danger: true, within: ctx.root }).then((yes) => {
          if (yes) void change(() => ctx.api.del<Overview>(`${API}/incidents`), "History cleared");
        }),
      { icon: "trash", disabled: !items.length },
    );
    const tone = (severity: string): Tone => (severity === "error" ? "error" : severity === "success" ? "ok" : severity === "warning" ? "warn" : "info");
    const table = h(
      "div",
      { class: "syn-table-wrap" },
      h(
        "table",
        { class: "syn-table" },
        h("thead", {}, h("tr", {}, h("th", {}, "What happened"), h("th", {}, "From"), h("th", {}, "Started"), h("th", {}, "Lasted"))),
        h(
          "tbody",
          {},
          ...items.slice(0, 200).map((item) =>
            h(
              "tr",
              {},
              h("td", {}, badge(item.resolvedAt ? "Over" : item.severity === "success" ? "Back" : "On now", item.resolvedAt ? "neutral" : tone(item.severity)), " ", item.title, item.detail ? h("div", { class: "small muted" }, item.detail) : null),
              h("td", { class: "small" }, item.sourceName || (item.sourceKind === "server" ? "This server" : "")),
              h("td", { class: "small" }, ago(item.startedAt)),
              h("td", { class: "small" }, item.durationSecs != null ? formatDuration(item.durationSecs) : item.resolvedAt ? "" : "still on"),
            ),
          ),
        ),
      ),
    );
    return [panelSection("History", [toolbar(clear), items.length ? table : emptyList("Nothing has happened yet. Outages, websites going down and alerts show here.")], { aside: h("span", { class: "small muted" }, `${items.length} kept`) })];
  }

  // ------------------------------------------------------------ life

  void load(true);
  const visible = (): void => {
    if (!document.hidden) void load();
  };
  const timer = window.setInterval(visible, REFRESH_MS);
  const licenses = (): void => void load(true);
  window.addEventListener(LICENSES_CHANGED, licenses);
  document.addEventListener("visibilitychange", visible);
  return () => {
    disposed = true;
    window.clearInterval(timer);
    window.removeEventListener(LICENSES_CHANGED, licenses);
    document.removeEventListener("visibilitychange", visible);
  };
}
