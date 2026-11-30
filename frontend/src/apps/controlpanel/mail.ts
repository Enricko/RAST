// Control Panel → Mail: the mail domain, receiving (the Cloudflare Email
// Worker), sending (Cloudflare Email Sending or another SMTP server) and
// the addresses: one per account by itself, shared ones for accounts and
// groups.

import "../mail/mail.css";

import { apiErrorMessage } from "../../core/api";
import { card, codeValue, copyButton, segmented, switchControl } from "../../core/components";
import { h } from "../../core/dom";
import { formatCount, relativeTime } from "../../core/format";
import { iconSvg } from "../../core/icons";
import { getRealtime } from "../../core/realtime";
import type { GroupSummary, Page, User } from "../../core/types";
import { confirmDialog, modal, promptDialog } from "../../core/ui";
import { pageIntro, type TabRenderContext } from "./common";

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

interface MailAdmin {
  domain: string | null;
  suggestedDomain: string | null;
  smtp: { host: string; port: number; security: "tls" | "starttls" | "none"; username: string; hasPassword: boolean; cloudflare: boolean } | null;
  cloudflareSmtp: { host: string; port: number; security: "tls"; username: string };
  inbound: {
    url: string | null;
    secretSet: boolean;
    last: { at: number; to: string; ok: boolean; detail: string } | null;
    worker: string;
  };
  addresses: AdminAddress[];
}

export async function renderMailTab(tab: TabRenderContext): Promise<(() => void) | void> {
  const { ctx, host, actions } = tab;
  host.replaceChildren();
  actions.replaceChildren();
  let view: MailAdmin | null = null;
  let disposed = false;
  const content = h("div", { class: "mail-admin" });
  host.append(pageIntro(null, "Email on your domain. Every account gets its own address; shared addresses go to accounts and groups."), content);

  async function load(): Promise<void> {
    try {
      view = await ctx.api.get<MailAdmin>("/api/mail/admin");
      if (!disposed) render();
    } catch (error) {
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
      return false;
    }
  }

  // ---- Tiles --------------------------------------------------------------
  function tile(icon: string, label: string, value: string, state: "ok" | "off" | "warn", action: string, onClick: () => void): HTMLElement {
    return h(
      "section",
      { class: `mail-tile is-${state}` },
      h("span", { class: "mail-tile-icon" }, iconSvg(icon, 20)),
      h("span", { class: "mail-tile-label small muted" }, label),
      h("strong", { class: "mail-tile-value" }, value),
      h("button", { class: "btn btn-sm", type: "button", onClick }, action),
    );
  }

  function render(): void {
    if (!view) return;
    const v = view;
    const last = v.inbound.last;
    const receiving = !v.inbound.secretSet
      ? { value: "Off", state: "off" as const }
      : last
        ? { value: last.ok ? `On · mail ${relativeTime(last.at)}` : `Refused mail ${relativeTime(last.at)}`, state: last.ok ? ("ok" as const) : ("warn" as const) }
        : { value: "Waiting for mail", state: "warn" as const };
    const sending = v.smtp ? { value: v.smtp.cloudflare ? "Cloudflare" : v.smtp.host, state: "ok" as const } : { value: "On this server only", state: "off" as const };
    const tiles = h(
      "div",
      { class: "mail-tiles" },
      tile("mail", "Domain", v.domain ?? "Not set", v.domain ? "ok" : "off", v.domain ? "Change" : "Set domain", () => void editDomain()),
      tile("inbox", "Receiving", receiving.value, receiving.state, "Set up", () => receivingDialog()),
      tile("send", "Sending", sending.value, sending.state, "Set up", () => sendingDialog()),
    );
    const blocks: HTMLElement[] = [tiles];
    if (v.domain) blocks.push(addressesCard(v));
    content.replaceChildren(...blocks);
  }

  // ---- Domain -------------------------------------------------------------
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

  // ---- Receiving ----------------------------------------------------------
  function receivingDialog(): void {
    const v = view;
    if (!v) return;
    const secretHost = h("div", { class: "mail-step-body" });
    const showSecret = (secret: string | null): void => {
      secretHost.replaceChildren(
        secret
          ? h("div", { class: "mail-secret" }, codeValue(secret, { copyLabel: "Copy secret" }), h("span", { class: "small muted" }, "Shown once: paste it into the Worker now."))
          : h("span", { class: "small muted" }, v.inbound.secretSet ? "A secret is set." : "Make a secret for the Worker."),
        h("button", { class: "btn btn-sm", type: "button", onClick: () => void newSecret() }, v.inbound.secretSet || secret ? "Make a new secret" : "Make a secret"),
      );
    };
    const newSecret = async (): Promise<void> => {
      if (v.inbound.secretSet) {
        const ok = await confirmDialog({
          title: "Make a new secret",
          message: "Mail stops arriving until the Worker has the new secret.",
          confirmLabel: "Make a new secret",
          within: ctx.root,
        });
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
    const step = (n: number, title: string, body: Node): HTMLElement =>
      h("li", { class: "mail-step" }, h("span", { class: "mail-step-n" }, String(n)), h("div", {}, h("strong", {}, title), body));
    const last = v.inbound.last;
    const body = h(
      "div",
      { class: "mail-setup" },
      h("p", { class: "muted small" }, `Cloudflare Email Routing receives mail for ${v.domain ?? "the domain"} and a small Worker passes it to RAST.`),
      h(
        "ol",
        { class: "mail-steps" },
        step(1, "Secret", secretHost),
        step(
          2,
          "Worker",
          h(
            "div",
            { class: "mail-step-body" },
            h("span", { class: "small muted" }, "Cloudflare → Workers & Pages → Create → Worker. Paste this code and deploy."),
            h("div", { class: "mail-code" }, h("pre", {}, v.inbound.worker), copyButton(v.inbound.worker, "Copy code")),
          ),
        ),
        step(
          3,
          "Variables",
          h(
            "div",
            { class: "mail-step-body" },
            h("span", { class: "small muted" }, "In the Worker's Settings → Variables and Secrets:"),
            h("div", { class: "mail-var" }, h("code", {}, "RAST_MAIL_URL"), v.inbound.url ? codeValue(v.inbound.url) : h("span", { class: "small muted" }, "Set public_url in rast.toml first.")),
            h("div", { class: "mail-var" }, h("code", {}, "RAST_MAIL_SECRET"), h("span", { class: "small muted" }, "the secret from step 1 (type: Secret)")),
          ),
        ),
        step(
          4,
          "Routing",
          h("div", { class: "mail-step-body" }, h("span", { class: "small muted" }, `Cloudflare → ${v.domain ?? "your domain"} → Email → Email Routing → Routing rules: send the catch-all (or each address) to this Worker. Addresses with a rule of their own keep it.`)),
        ),
      ),
      last
        ? h("p", { class: `small ${last.ok ? "muted" : "mail-warn"}` }, last.ok ? `Last mail: ${relativeTime(last.at)} for ${last.to}.` : `Last refused: ${last.to} (${last.detail}), ${relativeTime(last.at)}.`)
        : null,
    );
    modal({ title: "Receiving mail", body, wide: true, within: ctx.root, actions: [{ label: "Done", variant: "primary", onClick: (close) => close() }] });
  }

  // ---- Sending ------------------------------------------------------------
  function sendingDialog(): void {
    const v = view;
    if (!v) return;
    const saved = v.smtp;
    let mode: "cloudflare" | "smtp" = !saved || saved.cloudflare ? "cloudflare" : "smtp";
    const token = h("input", { class: "input", type: "password", autocomplete: "new-password", placeholder: saved?.cloudflare && saved.hasPassword ? "Saved (leave empty to keep)" : "API token" }) as HTMLInputElement;
    const hostInput = h("input", { class: "input", type: "text", value: saved && !saved.cloudflare ? saved.host : "", placeholder: "smtp.example.com", spellcheck: false }) as HTMLInputElement;
    const port = h("input", { class: "input", type: "number", value: String(saved && !saved.cloudflare ? saved.port : 587), min: "1", max: "65535" }) as HTMLInputElement;
    const security = h(
      "select",
      { class: "input" },
      ...[["tls", "TLS (465)"], ["starttls", "STARTTLS (587)"], ["none", "None"]].map(([value, label]) =>
        h("option", { value, selected: (saved && !saved.cloudflare ? saved.security : "starttls") === value }, label),
      ),
    ) as HTMLSelectElement;
    const user = h("input", { class: "input", type: "text", value: saved && !saved.cloudflare ? saved.username : "", autocomplete: "off", spellcheck: false }) as HTMLInputElement;
    const password = h("input", { class: "input", type: "password", autocomplete: "new-password", placeholder: saved && !saved.cloudflare && saved.hasPassword ? "Saved (leave empty to keep)" : "" }) as HTMLInputElement;
    const testTo = h("input", { class: "input", type: "email", placeholder: "Send a test to… (optional)" }) as HTMLInputElement;
    const result = h("div", { class: "small" });
    const row = (label: string, input: HTMLElement, hint?: string): HTMLElement =>
      h("label", { class: "field" }, h("span", { class: "field-label" }, label), input, hint ? h("span", { class: "field-hint" }, hint) : null);
    const cloudflare = h(
      "div",
      { class: "mail-form" },
      h("p", { class: "small muted" }, `Onboard ${v.domain ?? "the domain"} in Cloudflare → Email Service → Email Sending, then make an API token that may send email ("Email Sending: Edit").`),
      row("API token", token),
    );
    const other = h(
      "div",
      { class: "mail-form" },
      row("Server", hostInput),
      h("div", { class: "mail-form-pair" }, row("Port", port), row("Security", security)),
      row("User name", user),
      row("Password", password),
    );
    const switcher = segmented<"cloudflare" | "smtp">({
      items: [
        { value: "cloudflare", label: "Cloudflare" },
        { value: "smtp", label: "Other SMTP server" },
      ],
      value: mode,
      ariaLabel: "Sending service",
      onChange: (value) => {
        mode = value;
        cloudflare.hidden = value !== "cloudflare";
        other.hidden = value !== "smtp";
      },
    });
    cloudflare.hidden = mode !== "cloudflare";
    other.hidden = mode !== "smtp";
    const body = h(
      "div",
      { class: "mail-setup" },
      h("p", { class: "small muted" }, `Mail between ${v.domain ?? "your"} addresses stays on this server. Mail to other domains leaves through this service.`),
      switcher.el,
      cloudflare,
      other,
      h("div", { class: "mail-test" }, testTo, h("button", { class: "btn btn-sm", type: "button", disabled: !saved, onClick: () => void test() }, "Test")),
      result,
    );
    const payload = (): Record<string, unknown> =>
      mode === "cloudflare"
        ? { ...v.cloudflareSmtp, password: token.value }
        : { host: hostInput.value.trim(), port: Number(port.value) || 0, security: security.value, username: user.value.trim(), password: password.value };
    const test = async (): Promise<void> => {
      result.textContent = "Testing…";
      result.className = "small muted";
      try {
        const answer = await ctx.api.post<{ ok: boolean; detail: string }>("/api/mail/admin/smtp/test", { to: testTo.value.trim() || null });
        result.textContent = answer.ok ? `Works: ${answer.detail}.` : `Failed: ${answer.detail}`;
        result.className = answer.ok ? "small mail-ok" : "small mail-warn";
      } catch (error) {
        result.textContent = apiErrorMessage(error);
        result.className = "small mail-warn";
      }
    };
    const actionsList: Parameters<typeof modal>[0]["actions"] = [];
    if (saved) {
      actionsList.push({
        label: "Turn off",
        variant: "ghost",
        onClick: async (close) => {
          if (await call(() => ctx.api.put<MailAdmin>("/api/mail/admin/smtp", { host: "" }), "Mail to other domains is off.")) close();
        },
        keepOpen: true,
      });
    }
    actionsList.push({
      label: "Save",
      variant: "primary",
      keepOpen: true,
      onClick: async () => {
        if (mode === "cloudflare" && !token.value && !(saved?.cloudflare && saved.hasPassword)) {
          ctx.toast.error("Paste the API token.");
          return;
        }
        if (await call(() => ctx.api.put<MailAdmin>("/api/mail/admin/smtp", payload()), "Saved.")) {
          (body.querySelector(".mail-test .btn") as HTMLButtonElement | null)?.removeAttribute("disabled");
          await test();
        }
      },
    });
    modal({ title: "Sending mail", body, within: ctx.root, actions: actionsList });
  }

  // ---- Addresses ----------------------------------------------------------
  function addressesCard(v: MailAdmin): HTMLElement {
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
          h("button", { class: "btn btn-ghost btn-sm", type: "button", onClick: () => void addressDialog(a) }, "Edit"),
          removable ? h("button", { class: "btn btn-ghost btn-sm mail-danger", type: "button", onClick: () => void removeAddress(a) }, "Delete") : null,
        ),
      );
    });
    return card({
      title: "Addresses",
      actions: h("button", { class: "btn btn-primary btn-sm", type: "button", onClick: () => void addressDialog(null) }, iconSvg("plus", 14), h("span", {}, "Shared address")),
      children: [
        h(
          "table",
          { class: "table mail-table" },
          h("thead", {}, h("tr", {}, h("th", {}, "Address"), h("th", {}, "Held by"), h("th", {}, "Messages"), h("th", {}, ""), h("th", {}, ""))),
          h("tbody", {}, ...rows),
        ),
      ],
    });
  }

  async function addressDialog(address: AdminAddress | null): Promise<void> {
    const v = view;
    if (!v) return;
    const shared = !address || address.kind === "shared";
    const local = h("input", { class: "input", type: "text", placeholder: "dev", spellcheck: false, autocomplete: "off" }) as HTMLInputElement;
    const name = h("input", { class: "input", type: "text", value: address?.displayName ?? "", placeholder: shared ? "Dev Team" : "The account's name" }) as HTMLInputElement;
    const chosen = new Set((address?.members ?? []).map((m) => `${m.kind}:${m.id}`));
    const list = h("div", { class: "mail-pick" }, h("span", { class: "spinner" }));
    const body = h(
      "div",
      { class: "mail-form" },
      address
        ? h("p", {}, h("strong", {}, address.address))
        : h("label", { class: "field" }, h("span", { class: "field-label" }, "Address"), h("span", { class: "mail-local" }, local, h("span", { class: "muted" }, `@${v.domain}`))),
      h("label", { class: "field" }, h("span", { class: "field-label" }, "Name on mail"), name),
      shared ? h("div", { class: "field" }, h("span", { class: "field-label" }, "Held by"), list) : null,
    );
    if (shared) {
      void (async () => {
        try {
          const [groups, users] = await Promise.all([
            ctx.api.get<Page<GroupSummary>>("/api/groups", { page: 1, perPage: 200 }),
            ctx.api.get<Page<User>>("/api/users", { page: 1, perPage: 200 }),
          ]);
          const item = (kind: "group" | "user", id: number, label: string, hint: string): HTMLElement => {
            const key = `${kind}:${id}`;
            const box = h("input", { type: "checkbox", checked: chosen.has(key) }) as HTMLInputElement;
            box.addEventListener("change", () => (box.checked ? chosen.add(key) : chosen.delete(key)));
            return h("label", { class: "mail-pick-item" }, box, iconSvg(kind === "group" ? "users" : "user", 14), h("span", {}, label), h("span", { class: "small faint" }, hint));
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
  const realtime = getRealtime(ctx.events);
  const stop = realtime.onResync(() => void load());
  return () => {
    disposed = true;
    stop();
  };
}
