// File Station's share-link dialogs: make a link for one item, and see or
// stop the links you have.

import type { AppContext } from "../../core/app";
import { h } from "../../core/dom";
import { formatDateTime } from "../../core/format";
import { iconSvg } from "../../core/icons";
import { copyText, modal } from "../../core/ui";
import { friendlyFileError } from "./types";
import {
  DEFAULT_SHARE_EXPIRY_HOURS,
  SHARE_EXPIRY_OPTIONS,
  expiresIn,
  shareLinkAddress,
  type ShareLink,
} from "./share-links";

function addressRow(ctx: AppContext, address: string): HTMLElement {
  const input = h("input", { class: "input", type: "text", value: address, readOnly: true, ariaLabel: "Link" });
  input.addEventListener("focus", () => input.select());
  const copy = h(
    "button",
    {
      class: "btn btn-sm",
      type: "button",
      onClick: () => {
        void copyText(address).then((ok) => {
          if (ok) ctx.toast.success("Link copied");
          else ctx.toast.warning("Could not copy; select the link and copy it yourself.");
        });
      },
    },
    iconSvg("copy", 14),
    "Copy",
  );
  return h("div", { class: "row fs-share-address" }, input, copy);
}

/** Ask how long a link should last (and an optional password), then make it. */
export function openShareDialog(ctx: AppContext, path: string, name: string, kind: "file" | "dir"): void {
  const expiry = h("select", { class: "select", ariaLabel: "Link works for" });
  for (const option of SHARE_EXPIRY_OPTIONS) {
    const el = h("option", { value: String(option.hours) }, option.label);
    if (option.hours === DEFAULT_SHARE_EXPIRY_HOURS) el.selected = true;
    expiry.appendChild(el);
  }
  const password = h("input", {
    class: "input",
    type: "password",
    autocomplete: "new-password",
    placeholder: "No password",
  });
  const error = h("div", { class: "field-error", hidden: true });
  const result = h("div", { class: "fs-share-result", hidden: true });
  const what = kind === "dir" ? "this folder and everything in it" : "this file";
  const body = h(
    "div",
    { class: "fs-share-dialog" },
    h(
      "p",
      { class: "field-hint" },
      `Anyone with the link can download ${what} without signing in, until it expires or you stop it.`,
    ),
    h("label", { class: "field" }, h("span", { class: "field-label" }, "Link works for"), expiry),
    h(
      "label",
      { class: "field" },
      h("span", { class: "field-label" }, "Password (optional)"),
      password,
      h("span", { class: "field-hint" }, "Uses the same rules as account passwords."),
    ),
    error,
    result,
  );
  let created = false;
  const close = modal({
    title: `Share “${name}”`,
    body,
    session: ctx.dialog("share-link", { path }),
    actions: [
      { label: "Close", variant: "ghost", onClick: () => undefined },
      {
        label: "Create link",
        variant: "primary",
        keepOpen: true,
        onClick: async () => {
          if (created) {
            close();
            return;
          }
          error.hidden = true;
          try {
            const response = await ctx.api.post<{ link: ShareLink }>("/api/links", {
              path,
              expiresInHours: Number(expiry.value),
              ...(password.value ? { password: password.value } : {}),
            });
            created = true;
            password.value = "";
            expiry.disabled = true;
            password.disabled = true;
            const link = response.link;
            result.replaceChildren(
              h(
                "div",
                { class: "field-label" },
                `Link ready. It stops working ${formatDateTime(link.expiresAt)}.`,
              ),
              addressRow(ctx, shareLinkAddress(window.location.origin, link.url)),
            );
            result.hidden = false;
            const done = body.closest(".modal")?.querySelector<HTMLButtonElement>(".btn-primary");
            if (done) done.textContent = "Done";
          } catch (err) {
            error.textContent = friendlyFileError(err);
            error.hidden = false;
          }
        },
      },
    ],
  });
}

/** Your share links (administrators: everyone's), with a button to stop each. */
export function openShareLinksList(ctx: AppContext): void {
  const isAdmin = ctx.store.isAdmin();
  let everyone = false;
  const list = h("div", { class: "fs-share-list" });
  const render = async (): Promise<void> => {
    list.replaceChildren(h("div", { class: "muted" }, "Loading…"));
    try {
      const response = await ctx.api.get<{ items: ShareLink[] }>(`/api/links${everyone ? "?all=true" : ""}`);
      list.replaceChildren();
      if (response.items.length === 0) {
        list.appendChild(
          h("div", { class: "muted" }, "No share links. Right-click a file or folder and choose Share link."),
        );
        return;
      }
      for (const link of response.items) {
        const facts = [
          `Expires ${expiresIn(link.expiresAt)}`,
          `${link.downloads} download${link.downloads === 1 ? "" : "s"}`,
          link.hasPassword ? "password" : "",
          everyone ? `by ${link.owner}` : "",
        ].filter(Boolean);
        const stop = h(
          "button",
          {
            class: "btn btn-sm btn-danger",
            type: "button",
            onClick: async () => {
              try {
                await ctx.api.del(`/api/links/${encodeURIComponent(link.id)}`);
                ctx.toast.success("Link stopped");
                await render();
              } catch (err) {
                ctx.toast.error(`Could not stop the link: ${friendlyFileError(err)}`);
              }
            },
          },
          "Stop",
        );
        list.appendChild(
          h(
            "div",
            { class: "fs-share-item" },
            h(
              "div",
              { class: "fs-share-item-main" },
              h("div", { class: "fs-share-item-name", title: link.path }, iconSvg(link.kind === "dir" ? "folder" : "file", 15), link.path),
              h("div", { class: "field-hint" }, facts.join(" · ")),
              addressRow(ctx, shareLinkAddress(window.location.origin, link.url)),
            ),
            stop,
          ),
        );
      }
    } catch (err) {
      list.replaceChildren(h("div", { class: "field-error" }, `Could not load links: ${friendlyFileError(err)}`));
    }
  };
  const body = h("div", { class: "fs-share-dialog" });
  if (isAdmin) {
    const toggle = h("input", { type: "checkbox" });
    toggle.addEventListener("change", () => {
      everyone = toggle.checked;
      void render();
    });
    body.appendChild(h("label", { class: "row fs-share-everyone" }, toggle, "Show every account's links"));
  }
  body.appendChild(list);
  modal({
    title: "Share links",
    body,
    wide: true,
    session: ctx.dialog("share-links"),
    actions: [{ label: "Close", variant: "ghost", onClick: () => undefined }],
  });
  void render();
}
