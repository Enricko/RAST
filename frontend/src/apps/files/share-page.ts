// The page someone opens from a share link (`/s/<token>`): no account, no
// desktop. It shows the shared file, or the shared folder's contents, with
// download buttons, and asks for the password first when the link has one.

import { h } from "../../core/dom";
import { formatBytes, formatDateTime } from "../../core/format";
import { fileIcon, iconSvg } from "../../core/icons";
import { expiresIn, linkCrumbs, publicLinkUrl, type PublicLinkInfo } from "./share-links";

const GONE = "This link does not exist or has expired. Ask the person who sent it for a new one.";

function grantKey(token: string): string {
  return `rast.share-grant.${token.slice(0, 12)}`;
}

function readGrant(token: string): string | null {
  try {
    return window.sessionStorage.getItem(grantKey(token));
  } catch {
    return null;
  }
}

function saveGrant(token: string, grant: string | null): void {
  try {
    if (grant) window.sessionStorage.setItem(grantKey(token), grant);
    else window.sessionStorage.removeItem(grantKey(token));
  } catch {
    /* storage disabled: the grant lives in memory only */
  }
}

async function errorMessage(response: Response): Promise<string> {
  const body = (await response.json().catch(() => null)) as { message?: string } | null;
  return body?.message ?? `Something went wrong (error ${response.status}).`;
}

function downloadButton(href: string, label: string, primary = false): HTMLAnchorElement {
  const link = h("a", { class: `btn btn-sm ${primary ? "btn-primary" : "btn-ghost"}`, href, rel: "noopener" });
  link.setAttribute("download", "");
  link.append(iconSvg("download", 15), document.createTextNode(label));
  return link;
}

/** Render the share page for `token` into `root`. */
export function mountSharePage(root: HTMLElement, token: string): void {
  document.title = "Shared with you · RAST";
  root.replaceChildren();
  root.className = "auth-shell";
  const card = h("div", { class: "auth-card share-card" });
  root.appendChild(h("div", { class: "auth-layout auth-layout-fatal" }, card));
  let grant = readGrant(token);
  let sub = "";

  const show = (...nodes: Node[]) => card.replaceChildren(...nodes);
  const heading = (title: string, subtitle: string) => [
    h("h1", { class: "auth-title" }, title),
    h("div", { class: "auth-subtitle" }, subtitle),
  ];

  const askPassword = (problem = "") => {
    const input = h("input", {
      class: "input",
      type: "password",
      autocomplete: "off",
      placeholder: "Password",
      ariaLabel: "Password",
    });
    const error = h("div", { class: "field-error", hidden: !problem }, problem);
    const button = h("button", { class: "btn btn-primary", type: "submit" }, "Open");
    const form = h(
      "form",
      { class: "share-form" },
      ...heading("This link has a password", "Type the password you were given to see what's shared."),
      h("label", { class: "field" }, input),
      error,
      button,
    );
    form.addEventListener("submit", (event) => {
      event.preventDefault();
      if (!input.value) return;
      button.disabled = true;
      void fetch(publicLinkUrl(token, "unlock"), {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ password: input.value }),
      })
        .then(async (response) => {
          if (response.ok) {
            const body = (await response.json()) as { grant: string };
            grant = body.grant;
            saveGrant(token, grant);
            await load();
            return;
          }
          if (response.status === 404) {
            show(...heading("Link not available", GONE));
            return;
          }
          button.disabled = false;
          error.textContent = response.status === 403 ? "That password isn't right." : await errorMessage(response);
          error.hidden = false;
          input.select();
        })
        .catch(() => {
          button.disabled = false;
          error.textContent = "Could not reach the server. Check your connection and try again.";
          error.hidden = false;
        });
    });
    show(form);
    input.focus();
  };

  const showInfo = (info: PublicLinkInfo) => {
    const name = info.name ?? "Shared item";
    const expiry = info.expiresAt ? `Available until ${formatDateTime(info.expiresAt)} (${expiresIn(info.expiresAt)}).` : "";
    if (info.kind === "file" || info.entries === undefined) {
      const icon = h("div", { class: "share-file-icon" }, iconSvg(fileIcon({ name, kind: "file" }), 40));
      show(
        ...heading(name, `${formatBytes(info.size ?? 0)} · ${expiry}`),
        icon,
        h("div", { class: "row share-actions" }, downloadButton(publicLinkUrl(token, "download", "", grant), "Download", true)),
      );
      return;
    }
    const crumbs = h("nav", { class: "share-crumbs", ariaLabel: "Folder" });
    linkCrumbs(name, sub).forEach((crumb, index, all) => {
      if (index > 0) crumbs.appendChild(document.createTextNode(" / "));
      if (index === all.length - 1) {
        crumbs.appendChild(h("span", {}, crumb.label));
      } else {
        const back = h("button", { class: "btn btn-sm btn-ghost", type: "button" }, crumb.label);
        back.addEventListener("click", () => {
          sub = crumb.path;
          void load();
        });
        crumbs.appendChild(back);
      }
    });
    const list = h("div", { class: "share-list" });
    if (info.entries.length === 0) list.appendChild(h("div", { class: "muted" }, "This folder is empty."));
    for (const entry of info.entries) {
      const label = h("span", { class: "share-entry-name" }, entry.name);
      const icon = h("span", { class: "share-entry-icon" }, iconSvg(fileIcon(entry), 18));
      const row = h("div", { class: "share-entry" }, icon, label);
      if (entry.kind === "dir") {
        const open = h("button", { class: "btn btn-sm btn-ghost", type: "button" }, "Open");
        open.addEventListener("click", () => {
          sub = entry.path;
          void load();
        });
        row.append(h("span", { class: "muted" }), open);
      } else {
        row.append(
          h("span", { class: "muted" }, formatBytes(entry.size)),
          downloadButton(publicLinkUrl(token, "download", entry.path, grant), ""),
        );
      }
      list.appendChild(row);
    }
    show(
      ...heading(name, expiry),
      crumbs,
      list,
      h(
        "div",
        { class: "row share-actions" },
        downloadButton(publicLinkUrl(token, "download", sub, grant), sub ? "Download this folder" : "Download all", true),
      ),
    );
  };

  const load = async (): Promise<void> => {
    try {
      const response = await fetch(publicLinkUrl(token, "info", sub, grant));
      if (response.status === 404) {
        show(...heading("Link not available", sub ? "That folder isn't there any more." : GONE));
        return;
      }
      if (!response.ok) {
        show(...heading("Link not available", await errorMessage(response)));
        return;
      }
      const info = (await response.json()) as PublicLinkInfo;
      if (info.locked) {
        if (grant) {
          grant = null;
          saveGrant(token, null);
          askPassword("Your access ran out. Type the password again.");
        } else {
          askPassword();
        }
        return;
      }
      showInfo(info);
    } catch {
      show(...heading("Link not available", "Could not reach the server. Check your connection and try again."));
    }
  };

  show(...heading("Opening link…", ""));
  void load();
}
