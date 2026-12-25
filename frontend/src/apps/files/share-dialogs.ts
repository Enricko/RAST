// File Station's share-link dialogs: the links of one item, with a form for a
// new one, and the list of every link you have. A link can be copied, changed
// (how long it works, its password) and stopped where it is shown.

import type { AppContext } from "../../core/app";
import { h } from "../../core/dom";
import { formatDateTime } from "../../core/format";
import { iconSvg } from "../../core/icons";
import { debounceTask, getRealtime } from "../../core/realtime";
import { copyText, modal } from "../../core/ui";
import { friendlyFileError } from "./types";
import {
  defaultExpiry,
  expiryOptions,
  linkFacts,
  linkProblem,
  shareLinkAddress,
  type ShareLink,
  type ShareLinkList,
  type ShareRules,
} from "./share-links";

export async function copyLink(ctx: AppContext, link: ShareLink, done = "Link copied"): Promise<void> {
  const ok = await copyText(shareLinkAddress(window.location.origin, link.url));
  if (ok) ctx.toast.success(done);
  else ctx.toast.warning("Could not copy; select the link and copy it yourself.");
}

function addressRow(ctx: AppContext, link: ShareLink): HTMLElement {
  const address = shareLinkAddress(window.location.origin, link.url);
  const input = h("input", { class: "input", type: "text", value: address, readOnly: true, ariaLabel: "Link" });
  input.addEventListener("focus", () => input.select());
  const copy = h(
    "button",
    { class: "btn btn-sm", type: "button", onClick: () => void copyLink(ctx, link) },
    iconSvg("copy", 14),
    "Copy",
  );
  return h("div", { class: "row fs-share-address" }, input, copy);
}

function expirySelect(maxHours: number, chosen: number | null, label: string): HTMLSelectElement {
  const select = h("select", { class: "select", ariaLabel: label });
  for (const option of expiryOptions(maxHours)) {
    const el = h("option", { value: String(option.hours) }, option.label);
    el.selected = option.hours === chosen;
    select.appendChild(el);
  }
  return select;
}

/** How long a link works and its password, changed in place. */
function changeForm(ctx: AppContext, link: ShareLink, rules: ShareRules, close: (saved: boolean) => void): HTMLElement {
  const expiry = expirySelect(rules.maxHours, null, "Link works for");
  const keep = h("option", { value: "" }, `Until ${formatDateTime(link.expiresAt)}`);
  keep.selected = true;
  expiry.prepend(keep);
  const password = h("input", {
    class: "input",
    type: "password",
    autocomplete: "new-password",
    ariaLabel: "New password",
    placeholder: link.hasPassword ? "Keep the password" : "No password",
  });
  const without = h("input", { type: "checkbox" });
  without.addEventListener("change", () => {
    password.disabled = without.checked;
  });
  const error = h("div", { class: "field-error", hidden: true, role: "alert" });
  const save = h("button", { class: "btn btn-sm btn-primary", type: "submit" }, "Save");
  const form = h(
    "form",
    { class: "fs-share-change" },
    h("label", { class: "field" }, h("span", { class: "field-label" }, "Works from now for"), expiry),
    h("label", { class: "field" }, h("span", { class: "field-label" }, "New password"), password),
    link.hasPassword && !rules.passwordRequired
      ? h("label", { class: "row fs-share-everyone" }, without, "Open without a password")
      : null,
    error,
    h(
      "div",
      { class: "row fs-share-buttons" },
      h("button", { class: "btn btn-sm btn-ghost", type: "button", onClick: () => close(false) }, "Cancel"),
      save,
    ),
  );
  form.addEventListener("submit", (event) => {
    event.preventDefault();
    const change: { expiresInHours?: number; password?: string } = {};
    if (expiry.value) change.expiresInHours = Number(expiry.value);
    if (without.checked) change.password = "";
    else if (password.value.trim()) change.password = password.value;
    if (Object.keys(change).length === 0) {
      close(false);
      return;
    }
    save.disabled = true;
    ctx.api.patch(`/api/links/${encodeURIComponent(link.id)}`, change).then(
      () => {
        ctx.toast.success("Link changed");
        close(true);
      },
      (err: unknown) => {
        save.disabled = false;
        error.textContent = friendlyFileError(err);
        error.hidden = false;
      },
    );
  });
  return form;
}

/** One link: its address, what is known about it, Change and Stop. */
function linkCard(
  ctx: AppContext,
  link: ShareLink,
  rules: ShareRules,
  options: { named: boolean; reload: () => void },
): HTMLElement {
  const problem = linkProblem(link, true);
  const stop = h("button", { class: "btn btn-sm btn-danger", type: "button" }, "Stop");
  stop.addEventListener("click", () => {
    stop.disabled = true;
    ctx.api.del(`/api/links/${encodeURIComponent(link.id)}`).then(
      () => {
        ctx.toast.success("Link stopped");
        options.reload();
      },
      (err: unknown) => {
        stop.disabled = false;
        ctx.toast.error(`Could not stop the link: ${friendlyFileError(err)}`);
      },
    );
  });
  const change = h("button", { class: "btn btn-sm", type: "button", hidden: !rules.allowed }, "Change");
  const card = h(
    "div",
    { class: "fs-share-item", dataset: { link: link.id } },
    options.named
      ? h(
          "div",
          { class: "fs-share-item-name", title: link.path },
          iconSvg(link.kind === "dir" ? "folder" : "file", 15),
          link.path,
        )
      : null,
    addressRow(ctx, link),
    problem ? h("div", { class: "field-error" }, problem) : null,
    h(
      "div",
      { class: "row fs-share-foot" },
      h("span", { class: "field-hint", title: `Until ${formatDateTime(link.expiresAt)}` }, linkFacts(link).join(" · ")),
      change,
      stop,
    ),
  );
  change.addEventListener("click", () => {
    change.disabled = true;
    const form = changeForm(ctx, link, rules, (saved) => {
      form.remove();
      change.disabled = false;
      change.focus();
      if (saved) options.reload();
    });
    card.appendChild(form);
    form.querySelector<HTMLElement>("select")?.focus();
  });
  return card;
}

/**
 * Keep `draw` up to date while a dialog is open; a form somebody is filling
 * in is left alone. Returns what ends it.
 */
function keepLive(ctx: AppContext, host: HTMLElement, draw: () => void): () => void {
  const redraw = debounceTask(() => {
    if (!host.querySelector("form")) draw();
  }, 250);
  const realtime = getRealtime(ctx.events);
  const stops = [realtime.on("links.changed", () => redraw.run()), realtime.onResync(() => redraw.run())];
  return () => {
    redraw.cancel();
    for (const stop of stops) stop();
  };
}

/** The links of one item, and a form that makes another. */
export function openShareDialog(ctx: AppContext, path: string, name: string, kind: "file" | "dir"): void {
  const what = kind === "dir" ? "this folder and everything in it" : "this file";
  const existing = h("div", { class: "fs-share-list" });
  const fields = h("div", { class: "fs-share-dialog" });
  const error = h("div", { class: "field-error", hidden: true, role: "alert" });
  let expiry: HTMLSelectElement | null = null;
  let password: HTMLInputElement | null = null;

  const drawLinks = (list: ShareLinkList): void => {
    const links = list.items.filter((link) => link.path === path);
    existing.replaceChildren(
      ...(links.length > 0
        ? [h("div", { class: "field-label" }, links.length === 1 ? "It has a link" : `It has ${links.length} links`)]
        : []),
      ...links.map((link) => linkCard(ctx, link, list, { named: false, reload: () => void load() })),
    );
    existing.hidden = links.length === 0;
  };
  const drawForm = (list: ShareLinkList): void => {
    const create = body.closest(".modal")?.querySelector<HTMLButtonElement>(".modal-foot .btn-primary");
    if (create) create.hidden = !list.allowed;
    if (!list.allowed) {
      fields.replaceChildren(
        h("p", { class: "field-hint" }, "An administrator turned share links off for your account. Ask them if you need one."),
      );
      return;
    }
    expiry = expirySelect(list.maxHours, defaultExpiry(list.maxHours), "Link works for");
    password = h("input", {
      class: "input",
      type: "password",
      autocomplete: "new-password",
      placeholder: list.passwordRequired ? "Needed on this server" : "No password",
    });
    fields.replaceChildren(
      h("label", { class: "field" }, h("span", { class: "field-label" }, "New link works for"), expiry),
      h(
        "label",
        { class: "field" },
        h("span", { class: "field-label" }, list.passwordRequired ? "Password" : "Password (optional)"),
        password,
        h("span", { class: "field-hint" }, "Uses the same rules as account passwords."),
      ),
    );
  };
  let formDrawn = "";
  const load = async (): Promise<void> => {
    try {
      const list = await ctx.api.get<ShareLinkList>("/api/links", { check: true });
      drawLinks(list);
      // Drawn again only when the rules changed: somebody may be typing.
      const rules = `${list.allowed}|${list.passwordRequired}|${list.maxHours}`;
      if (rules !== formDrawn) drawForm(list);
      formDrawn = rules;
    } catch (err) {
      error.textContent = friendlyFileError(err);
      error.hidden = false;
    }
  };
  const body = h(
    "div",
    { class: "fs-share-dialog" },
    h("p", { class: "field-hint" }, `Anyone with a link can download ${what} without signing in, until it expires or you stop it.`),
    existing,
    fields,
    error,
  );
  const stopLive = keepLive(ctx, existing, () => void load());
  modal({
    title: `Share “${name}”`,
    body,
    session: ctx.dialog("share-link", { path, name, kind }),
    onClose: stopLive,
    actions: [
      { label: "Close", variant: "ghost", onClick: () => undefined },
      {
        label: "Create link",
        variant: "primary",
        keepOpen: true,
        onClick: async () => {
          if (!expiry || !password) return;
          error.hidden = true;
          try {
            const response = await ctx.api.post<{ link: ShareLink }>("/api/links", {
              path,
              expiresInHours: Number(expiry.value),
              ...(password.value ? { password: password.value } : {}),
            });
            password.value = "";
            await copyLink(ctx, response.link, "Link ready and copied");
            await load();
            existing.querySelector(`[data-link="${response.link.id}"]`)?.classList.add("is-new");
            existing.scrollIntoView({ block: "nearest" });
          } catch (err) {
            error.textContent = friendlyFileError(err);
            error.hidden = false;
          }
        },
      },
    ],
  });
  void load();
}

/** Every share link you have. */
export function openShareLinksList(ctx: AppContext): void {
  const list = h("div", { class: "fs-share-list" }, h("div", { class: "muted" }, "Loading…"));
  const load = async (): Promise<void> => {
    try {
      const response = await ctx.api.get<ShareLinkList>("/api/links", { check: true });
      list.replaceChildren(
        ...(response.items.length === 0
          ? [
              h(
                "div",
                { class: "muted" },
                response.allowed
                  ? "You have no share links. Right-click a file or folder and choose Share link."
                  : "An administrator turned share links off for your account.",
              ),
            ]
          : response.items.map((link) => linkCard(ctx, link, response, { named: true, reload: () => void load() }))),
      );
    } catch (err) {
      list.replaceChildren(h("div", { class: "field-error" }, `Could not load links: ${friendlyFileError(err)}`));
    }
  };
  const actions: Parameters<typeof modal>[0]["actions"] = [];
  if (ctx.store.isAdmin()) {
    actions.push({
      label: "Every account's links",
      variant: "ghost",
      onClick: () => ctx.openApp("controlpanel", { tab: "links" }),
    });
  }
  actions.push({ label: "Close", variant: "primary", onClick: () => undefined });
  modal({
    title: "Your share links",
    body: h("div", { class: "fs-share-dialog" }, list),
    wide: true,
    session: ctx.dialog("share-links"),
    onClose: keepLive(ctx, list, () => void load()),
    actions,
  });
  void load();
}
