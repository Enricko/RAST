// One-click app catalog: well-known self-hosted apps (Nextcloud, Jellyfin, …)
// installed from a short form instead of a pasted Compose file. Templates come
// from the server (`GET /api/apps/catalog`); installing posts the form to
// `POST /api/apps/catalog/{id}/install`, which renders the template into a
// normal RAST app, downloads its images and starts it.

import type { AppContext } from "../../core/app";
import { h } from "../../core/dom";
import { iconSvg } from "../../core/icons";
import { opensLocalhost } from "../../core/links";
import { copyText, errorMessage, modal } from "../../core/ui";
import type { AppLifecycle } from "../../components/lifecycle";
import { jobProgressFraction, jobProgressLabel, watchJob } from "../../components/jobs";
import { formError, progressBar } from "../../components/states";
import { suggestHostPort, usedHostPorts, type EngineContainer } from "./model";

// ---------------------------------------------------------------- data model

export type CatalogFieldKind = "port" | "text" | "username" | "password" | "secret" | "host" | "hosts" | "timezone";

export interface CatalogField {
  key: string;
  label: string;
  kind: CatalogFieldKind;
  default?: string;
  help?: string;
  prefill?: "hostname" | "timezone";
}

export interface CatalogTemplate {
  id: string;
  name: string;
  category: string;
  summary: string;
  description: string;
  website: string;
  color: string;
  monogram: string;
  images: string[];
  notes: string[];
  open?: { port: string; path: string };
  fields: CatalogField[];
  compose: string;
}

/** Same bounds as the server (src/docker/catalog). */
export const MIN_PASSWORD_LENGTH = 8;
const USERNAME = /^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$/;
const TIMEZONE = /^[A-Za-z0-9/_+-]{1,64}$/;
const HOST = /^[A-Za-z0-9.:[\]-]{1,253}$/;

/** Fields the user fills in (generated secrets are not shown). */
export function visibleFields(template: CatalogTemplate): CatalogField[] {
  return template.fields.filter((field) => field.kind !== "secret");
}

export function catalogCategories(templates: CatalogTemplate[]): string[] {
  return [...new Set(templates.map((t) => t.category))].sort((a, b) => a.localeCompare(b));
}

export function filterCatalog(templates: CatalogTemplate[], query: string, category: string): CatalogTemplate[] {
  const words = query.trim().toLowerCase().split(/\s+/).filter(Boolean);
  return templates.filter((template) => {
    if (category && template.category !== category) return false;
    if (words.length === 0) return true;
    const text = `${template.name} ${template.summary} ${template.category} ${template.description}`.toLowerCase();
    return words.every((word) => text.includes(word));
  });
}

/** Names of the Compose projects already running a template's main image. */
export function installedProjects(template: CatalogTemplate, containers: EngineContainer[]): string[] {
  const main = template.images[0];
  if (!main) return [];
  const projects = new Set<string>();
  for (const container of containers) {
    if (container.image === main && container.project) projects.add(container.project);
  }
  return [...projects].sort();
}

/** A password that is easy to copy: no look-alike characters. */
export function generatePassword(length = 20, fill: (bytes: Uint8Array) => Uint8Array = (b) => crypto.getRandomValues(b)): string {
  const alphabet = "abcdefghijkmnopqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ23456789";
  const out: string[] = [];
  // Rejection sampling keeps every character equally likely.
  const limit = 256 - (256 % alphabet.length);
  while (out.length < length) {
    for (const byte of fill(new Uint8Array(length * 2))) {
      if (byte < limit) out.push(alphabet[byte % alphabet.length]!);
      if (out.length === length) break;
    }
  }
  return out.join("");
}

export interface FormEnvironment {
  /** Address the browser uses for RAST (`location.hostname`). */
  hostname: string;
  /** The browser's IANA time zone. */
  timezone: string;
  /** `port/protocol` already published on this server. */
  used: Set<string>;
  password?: () => string;
}

/** Ready-to-install values: free ports, defaults, generated passwords. */
export function initialValues(template: CatalogTemplate, env: FormEnvironment): Record<string, string> {
  const values: Record<string, string> = {};
  const taken = new Set(env.used);
  for (const field of visibleFields(template)) {
    switch (field.kind) {
      case "port": {
        const wanted = Number(field.default) || 8080;
        const port = suggestHostPort(wanted, "tcp", taken);
        taken.add(`${port}/tcp`);
        taken.add(`${port}/udp`);
        values[field.key] = String(port);
        break;
      }
      case "password":
        values[field.key] = (env.password ?? (() => generatePassword()))();
        break;
      case "host":
      case "hosts":
        values[field.key] = field.prefill === "hostname" && env.hostname ? env.hostname : (field.default ?? "");
        break;
      case "timezone":
        values[field.key] = field.prefill === "timezone" && TIMEZONE.test(env.timezone) ? env.timezone : (field.default ?? "UTC");
        break;
      default:
        values[field.key] = field.default ?? "";
    }
  }
  return values;
}

/** The same checks the server makes, so mistakes show before anything is sent. */
export function installErrors(template: CatalogTemplate, values: Record<string, string>, used: Set<string>): Array<{ key: string; message: string }> {
  const errors: Array<{ key: string; message: string }> = [];
  const ports = new Map<number, string>();
  for (const field of visibleFields(template)) {
    const raw = values[field.key] ?? "";
    const value = field.kind === "password" ? raw : raw.trim();
    const fail = (message: string) => errors.push({ key: field.key, message });
    if (/[\u0000-\u001f\u007f]/.test(raw)) {
      fail(`${field.label} must be one line of text.`);
      continue;
    }
    switch (field.kind) {
      case "port": {
        const port = Number(value);
        if (!/^\d+$/.test(value) || port < 1 || port > 65535) {
          fail(`${field.label} must be a number from 1 to 65535.`);
          break;
        }
        const other = ports.get(port);
        if (other) fail(`${other} and ${field.label} can't both use port ${port}.`);
        else if (used.has(`${port}/tcp`)) fail(`Port ${port} is already used by another container. Pick another ${field.label.toLowerCase()}.`);
        ports.set(port, field.label);
        break;
      }
      case "username":
        if (!USERNAME.test(value)) fail(`${field.label} must start with a letter or digit and use only letters, digits, “.”, “_” and “-”.`);
        break;
      case "password":
        if ([...value].length < MIN_PASSWORD_LENGTH) fail(`${field.label} must be at least ${MIN_PASSWORD_LENGTH} characters.`);
        else if ([...value].length > 128) fail(`${field.label} must be at most 128 characters.`);
        break;
      case "host":
        if (!value) fail(`${field.label} is required.`);
        else if (!HOST.test(value)) fail(`${field.label}: “${value}” is not a host name or IP address.`);
        break;
      case "hosts": {
        const hosts = value.split(/[\s,]+/).filter(Boolean);
        if (hosts.length === 0) fail(`${field.label} is required.`);
        else if (hosts.length > 10) fail(`${field.label} accepts at most 10 addresses.`);
        else {
          const bad = hosts.find((host) => !HOST.test(host));
          if (bad) fail(`${field.label}: “${bad}” is not a host name or IP address.`);
        }
        break;
      }
      case "timezone":
        if (!TIMEZONE.test(value)) fail(`${field.label} must be a time zone name such as Asia/Jakarta.`);
        break;
      case "text":
        if (!value) fail(`${field.label} is required.`);
        else if ([...value].length > 200) fail(`${field.label} must be at most 200 characters.`);
        break;
      default:
        break;
    }
  }
  return errors;
}

/** The address of the app's web page, or null when it has none: on the server's localhost where RAST's web browser opens that (`localhost`). */
export function openUrl(
  template: CatalogTemplate,
  values: Record<string, string>,
  location: { protocol: string; hostname: string },
  localhost = false,
): string | null {
  if (!template.open) return null;
  const port = values[template.open.port];
  if (!port) return null;
  const name = localhost ? "localhost" : location.hostname;
  const host = name.includes(":") && !name.startsWith("[") ? `[${name}]` : name;
  // Apps serve plain HTTP on their port; RAST itself may be behind HTTPS.
  return `http://${host}:${port}${template.open.path || "/"}`;
}

// ------------------------------------------------------------------ the view

export interface CatalogViewDeps {
  templates: CatalogTemplate[];
  containers: EngineContainer[];
  query: string;
  category: string;
  canInstall: boolean;
  onCategory: (category: string) => void;
  onInstall: (template: CatalogTemplate) => void;
}

/** The grid of app cards with category chips. */
export function renderCatalogGrid(deps: CatalogViewDeps): HTMLElement {
  const categories = catalogCategories(deps.templates);
  const chips = h("div", { class: "dk-catalog-cats", role: "group", ariaLabel: "Category" });
  for (const category of ["", ...categories]) {
    const active = deps.category === category;
    const chip = h("button", { class: `dk-segment${active ? " is-active" : ""}`, type: "button", ariaPressed: active }, category || "All");
    chip.addEventListener("click", () => deps.onCategory(category));
    chips.append(chip);
  }
  const shown = filterCatalog(deps.templates, deps.query, deps.category);
  const grid = h("div", { class: "dk-catalog-grid" });
  for (const template of shown) grid.append(catalogCard(template, deps));
  const body = h("div", { class: "dk-catalog" }, chips);
  if (shown.length === 0) {
    body.append(h("div", { class: "dk-empty muted" }, deps.query.trim() ? `No app matches “${deps.query.trim()}”.` : "No apps in this category."));
  } else {
    body.append(grid);
  }
  return body;
}

/** Letters for a coloured tile: white, or dark where white is hard to read. */
export function inkOn(color: string): string {
  const light = [1, 3, 5].map((at) => {
    const part = Number.parseInt(color.slice(at, at + 2), 16) / 255;
    return part <= 0.04045 ? part / 12.92 : ((part + 0.055) / 1.055) ** 2.4;
  });
  const y = 0.2126 * light[0]! + 0.7152 * light[1]! + 0.0722 * light[2]!;
  // 3:1 is what large, bold letters need.
  return 1.05 / (y + 0.05) >= 3 ? "#ffffff" : "#10161d";
}

export function appTile(template: Pick<CatalogTemplate, "color" | "monogram" | "name">, size = 44): HTMLElement {
  const tile = h("span", { class: "dk-catalog-tile", ariaHidden: true }, template.monogram || template.name.slice(0, 2));
  const color = /^#[0-9a-fA-F]{6}$/.test(template.color) ? template.color : "#64748b";
  tile.style.setProperty("--tile", color);
  tile.style.setProperty("--tile-ink", inkOn(color));
  tile.style.width = `${size}px`;
  tile.style.height = `${size}px`;
  tile.style.fontSize = `${Math.round(size * 0.38)}px`;
  return tile;
}

function catalogCard(template: CatalogTemplate, deps: CatalogViewDeps): HTMLElement {
  const installed = installedProjects(template, deps.containers);
  const install = h(
    "button",
    { class: "btn btn-primary btn-sm", type: "button", disabled: !deps.canInstall, title: deps.canInstall ? `Install ${template.name}` : "Docker is not ready" },
    iconSvg("download", 13),
    h("span", {}, installed.length ? "Install again" : "Install"),
  );
  install.addEventListener("click", () => deps.onInstall(template));
  return h(
    "article",
    { class: "dk-catalog-card", ariaLabel: template.name },
    h(
      "div",
      { class: "dk-catalog-card-head" },
      appTile(template),
      h(
        "div",
        { class: "dk-catalog-card-title" },
        h("h3", {}, template.name),
        h("span", { class: "muted small" }, template.category),
      ),
      installed.length ? h("span", { class: "dk-catalog-badge", title: `Running as ${installed.join(", ")}` }, "Installed") : null,
    ),
    h("p", { class: "dk-catalog-summary" }, template.summary),
    h("div", { class: "dk-catalog-card-foot" }, h("span", { class: "muted small mono dk-catalog-image", title: template.images.join("\n") }, template.images[0] ?? ""), install),
  );
}

// ------------------------------------------------------------ install dialog

export interface InstallDialogDeps {
  ctx: AppContext;
  lc: AppLifecycle;
  template: CatalogTemplate;
  containers: EngineContainer[];
  /** The app was created (whether or not it started). */
  onInstalled: (name: string) => void;
}

export function openInstallDialog(deps: InstallDialogDeps): void {
  const { ctx, template } = deps;
  const used = usedHostPorts(deps.containers);
  // RAST's own port is taken too.
  const ownPort = Number(window.location.port || (window.location.protocol === "https:" ? 443 : 80));
  used.add(`${ownPort}/tcp`);
  const timezone = (() => {
    try {
      return Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC";
    } catch {
      return "UTC";
    }
  })();
  const values = initialValues(template, { hostname: window.location.hostname, timezone, used });
  const session = ctx.dialog("catalog-install", { id: template.id });

  const nameInput = h("input", { class: "input", type: "text", value: template.name, autocomplete: "off", spellcheck: false, ariaLabel: "App name" });
  const inputs = new Map<string, HTMLInputElement>();
  const fieldRows: HTMLElement[] = [];
  for (const field of visibleFields(template)) {
    const input = h("input", {
      class: `input${field.kind === "port" ? " dk-catalog-port" : ""}${field.kind === "password" ? " mono" : ""}`,
      type: field.kind === "port" ? "number" : "text",
      value: values[field.key] ?? "",
      autocomplete: "off",
      spellcheck: false,
      ariaLabel: field.label,
      ...(field.kind === "port" ? { min: "1", max: "65535", inputMode: "numeric" } : {}),
    });
    inputs.set(field.key, input);
    let control: HTMLElement = input;
    if (field.kind === "password") {
      const copy = h("button", { class: "btn btn-subtle btn-sm", type: "button", title: "Copy password" }, iconSvg("copy", 13), h("span", {}, "Copy"));
      copy.addEventListener("click", () => {
        void copyText(input.value).then((ok) => (ok ? ctx.toast.success("Password copied") : ctx.toast.warning("Copy it by hand: the browser blocked the clipboard.")));
      });
      const regenerate = h("button", { class: "appmgmt-icon-btn", type: "button", title: "New password", ariaLabel: "New password" }, iconSvg("refresh", 14));
      regenerate.addEventListener("click", () => {
        input.value = generatePassword();
      });
      control = h("div", { class: "dk-catalog-secret" }, input, regenerate, copy);
    }
    const hint = field.help || (field.kind === "port" ? "Port on this server where the app answers." : "");
    fieldRows.push(
      h(
        "label",
        { class: "field" },
        h("span", { class: "field-label" }, field.label),
        control,
        hint ? h("span", { class: "field-hint" }, hint) : null,
      ),
    );
  }

  const generated = template.fields.filter((field) => field.kind === "secret");
  const notes = [
    ...template.notes,
    ...(generated.length ? [`RAST creates the ${generated.map((f) => f.label.toLowerCase()).join(" and ")} for you and keeps ${generated.length === 1 ? "it" : "them"} encrypted.`] : []),
  ];
  const compose = h(
    "details",
    { class: "dk-run-more" },
    h("summary", {}, "Compose file"),
    h("pre", { class: "dk-catalog-compose mono small" }, template.compose),
    h("p", { class: "small muted" }, "Settings are read from the app’s environment, so you can change them later by redeploying the app."),
  );
  const validation = formError("");
  const progress = progressBar();
  progress.el.classList.add("hidden");
  const status = h("div", { class: "small muted", role: "status" });
  const form = h(
    "div",
    { class: "col dk-run-form" },
    h(
      "div",
      { class: "dk-catalog-intro" },
      appTile(template, 52),
      h(
        "div",
        { class: "col" },
        h("p", { class: "dk-catalog-description" }, template.description),
        h("a", { class: "small", href: template.website, target: "_blank", rel: "noopener noreferrer" }, "Website", " ", iconSvg("external", 11)),
      ),
    ),
    h("label", { class: "field" }, h("span", { class: "field-label" }, "App name"), nameInput, h("span", { class: "field-hint" }, "Shown in Docker; also names its containers and volumes.")),
    ...fieldRows,
    notes.length ? h("ul", { class: "dk-catalog-notes small" }, ...notes.map((note) => h("li", {}, note))) : null,
    compose,
    h("p", { class: "small muted dk-run-note" }, `Downloads ${template.images.join(", ")} and runs as a RAST app: start, stop, redeploy and back it up like your other apps.`),
    progress.el,
    status,
    validation,
  );

  const read = (): Record<string, string> => {
    const out: Record<string, string> = {};
    for (const [key, input] of inputs) out[key] = input.value;
    return out;
  };

  let submitted = false;
  modal({
    within: ctx.root,
    title: `Install ${template.name}`,
    body: form,
    wide: true,
    session,
    actions: [
      { label: "Cancel", variant: "ghost", onClick: () => {} },
      {
        label: "Install",
        variant: "primary",
        keepOpen: true,
        onClick: async (closeDialog) => {
          if (submitted) return;
          validation.textContent = "";
          const name = nameInput.value.trim();
          if (!name) {
            validation.textContent = "Enter a name for the app.";
            nameInput.focus();
            return;
          }
          const current = read();
          const errors = installErrors(template, current, used);
          if (errors.length) {
            validation.textContent = errors[0]!.message;
            inputs.get(errors[0]!.key)?.focus();
            return;
          }
          submitted = true;
          progress.el.classList.remove("hidden");
          progress.setError(false);
          progress.update(0.04);
          status.textContent = "Checking the settings…";
          try {
            const response = await ctx.api.post<{ jobId?: string }>(`/api/apps/catalog/${encodeURIComponent(template.id)}/install`, { name, values: current });
            deps.onInstalled(name);
            if (response?.jobId) {
              status.textContent = "Downloading…";
              const outcome = await watchJob(ctx, deps.lc, response.jobId, (update) => {
                progress.update(jobProgressFraction(update));
                status.textContent = jobProgressLabel(update) || "Installing…";
              });
              if (outcome.status !== "done") {
                progress.setError(true);
                validation.textContent =
                  outcome.status === "failed"
                    ? `${name} could not start: ${outcome.error ?? "unknown error"}. The app was created; open it in Containers to see its logs or redeploy it.`
                    : "The installation was cancelled. The app was created; redeploy it from Containers to finish.";
                deps.onInstalled(name);
                return;
              }
            }
            progress.update(1);
            deps.onInstalled(name);
            closeDialog();
            showDone(deps, name, current);
          } catch (error) {
            progress.setError(true);
            status.textContent = "";
            validation.textContent = errorMessage(error);
            submitted = false;
          }
        },
      },
    ],
  });
  window.setTimeout(() => {
    nameInput.focus();
    nameInput.select();
  }, 40);
}

function showDone(deps: InstallDialogDeps, name: string, values: Record<string, string>): void {
  const { ctx, template } = deps;
  const url = openUrl(template, values, window.location, opensLocalhost(ctx));
  const body = h(
    "div",
    { class: "col dk-run-form" },
    h(
      "div",
      { class: "dk-catalog-intro" },
      appTile(template, 52),
      h("div", { class: "col" }, h("strong", {}, `${name} is running`), h("span", { class: "small muted" }, "Some apps need a minute after the first start before their page loads.")),
    ),
    url ? h("a", { class: "btn btn-primary dk-catalog-open", href: url, target: "_blank", rel: "noopener noreferrer" }, `Open ${template.name}`, " ", iconSvg("external", 12)) : null,
    template.notes.length ? h("ul", { class: "dk-catalog-notes small" }, ...template.notes.map((note) => h("li", {}, note))) : null,
  );
  modal({ within: ctx.root, title: `${name} is installed`, body, actions: [{ label: "Close", variant: "ghost", onClick: () => {} }] });
}
