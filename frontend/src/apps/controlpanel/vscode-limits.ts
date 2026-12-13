// Control Panel → Settings → VS Code: how much memory and how many processor
// cores each person's VS Code may use, for administrators and for everyone
// else. The server gives the new limits to VS Codes that run at once; less
// memory waits until they start again, so what runs in them goes on.

import { apiErrorMessage } from "../../core/api";
import { h } from "../../core/dom";
import type { TabRenderContext } from "./common";
import { applyBar, hint, numberField, panelSection } from "./panel";

export interface Limits {
  memoryMb: number;
  cpus: number;
}

export interface LimitPair {
  admin: Limits;
  user: Limits;
}

export interface VsCodeLimits extends LimitPair {
  installed: boolean;
  defaults: LimitPair;
  minMemoryMb: number;
  host: Limits;
  applied?: { now: number; later: number; failed: number };
}

const PATH = "/api/settings/vscode";

/** Whole gigabytes, as the page shows and takes them. */
export function toGb(memoryMb: number): number {
  return Math.max(1, Math.floor(memoryMb / 1024));
}

/** The limits a person typed; a value left as it was is sent back exactly. */
export function typedLimits(saved: Limits, gb: number, cpus: number): Limits {
  return { memoryMb: gb === toGb(saved.memoryMb) ? saved.memoryMb : gb * 1024, cpus };
}

/** What is wrong with the typed numbers, or null. */
export function limitsError(who: string, gb: number, cpus: number, host: Limits, minMemoryMb: number): string | null {
  const least = toGb(minMemoryMb);
  const most = toGb(host.memoryMb);
  if (!Number.isInteger(gb) || gb < least || gb > most) return `${who}: memory is between ${least} and ${most} GB on this server.`;
  if (!Number.isInteger(cpus) || cpus < 1 || cpus > host.cpus) return `${who}: choose between 1 and ${host.cpus} cores.`;
  return null;
}

/** What saving did, in one line. */
export function appliedMessage(applied: VsCodeLimits["applied"]): string {
  if (!applied || applied.now + applied.later + applied.failed === 0) return "Saved. VS Code starts with these limits.";
  if (applied.failed) return "Saved. A VS Code that is running gets these limits the next time it starts.";
  if (applied.later) return "Saved. The lower memory limit applies the next time VS Code starts.";
  return "Saved. Running VS Codes use these limits now.";
}

const coresText = (cpus: number): string => `${cpus} ${cpus === 1 ? "core" : "cores"}`;
const limitsText = (limits: Limits): string => `${toGb(limits.memoryMb)} GB and ${coresText(limits.cpus)}`;

/** The page's body, and what reads the server's values again. */
export async function renderVsCodeLimits(tab: TabRenderContext): Promise<{ el: HTMLElement; refresh: () => Promise<void> }> {
  const { ctx } = tab;
  let saved = await ctx.api.get<VsCodeLimits>(PATH);
  let saving = false;

  const alert = h("div", { class: "banner banner-error", hidden: true, role: "alert" });
  const showError = (text: string | null): void => {
    alert.hidden = !text;
    alert.textContent = text ?? "";
    if (text) alert.scrollIntoView({ block: "nearest" });
  };

  const group = (who: string, limits: Limits) => {
    const memory = numberField({
      label: "Memory",
      value: toGb(limits.memoryMb),
      min: toGb(saved.minMemoryMb),
      max: toGb(saved.host.memoryMb),
      unit: "GB",
      onInput: () => sync(),
    });
    const cpus = numberField({
      label: "Processor cores",
      value: limits.cpus,
      min: 1,
      max: saved.host.cpus,
      unit: `of ${saved.host.cpus}`,
      onInput: () => sync(),
    });
    memory.input.setAttribute("aria-label", `${who}: memory in GB`);
    cpus.input.setAttribute("aria-label", `${who}: processor cores`);
    // An empty box is not zero.
    const read = (input: HTMLInputElement): number => (input.value.trim() ? Number(input.value) : Number.NaN);
    return {
      nodes: [memory.el, cpus.el],
      gb: () => read(memory.input),
      cpus: () => read(cpus.input),
      set: (next: Limits) => {
        memory.input.value = String(toGb(next.memoryMb));
        cpus.input.value = String(next.cpus);
      },
    };
  };
  const admin = group("Administrators", saved.admin);
  const user = group("Other users", saved.user);

  const isDirty = (): boolean =>
    admin.gb() !== toGb(saved.admin.memoryMb) ||
    admin.cpus() !== saved.admin.cpus ||
    user.gb() !== toGb(saved.user.memoryMb) ||
    user.cpus() !== saved.user.cpus;
  const show = (limits: LimitPair): void => {
    admin.set(limits.admin);
    user.set(limits.user);
    showError(null);
    sync();
  };

  const bar = applyBar({
    onReset: () => show(saved),
    onApply: async () => {
      const error =
        limitsError("Administrators", admin.gb(), admin.cpus(), saved.host, saved.minMemoryMb) ??
        limitsError("Other users", user.gb(), user.cpus(), saved.host, saved.minMemoryMb);
      showError(error);
      if (error) return;
      saving = true;
      try {
        saved = await ctx.api.put<VsCodeLimits>(PATH, {
          admin: typedLimits(saved.admin, admin.gb(), admin.cpus()),
          user: typedLimits(saved.user, user.gb(), user.cpus()),
        });
        show(saved);
        ctx.toast.success(appliedMessage(saved.applied));
      } catch (failure) {
        showError(apiErrorMessage(failure));
      } finally {
        saving = false;
      }
    },
  });
  function sync(): void {
    bar.setDirty(isDirty());
  }

  const useDefaults = h(
    "button",
    {
      class: "btn btn-sm",
      type: "button",
      onClick: () => {
        show(saved.defaults);
      },
    },
    "Use recommended",
  );

  const el = h(
    "div",
    {},
    alert,
    panelSection("Administrators", admin.nodes),
    panelSection("Other users", user.nodes),
    panelSection("About these limits", [
      hint(
        `The most one person's VS Code may use, with everything that runs in it: terminals, builds and extensions. This server has ${limitsText(saved.host)}; several people share them.`,
      ),
      hint("More memory and a change of cores apply at once, and running work goes on. Less memory applies the next time VS Code starts."),
      saved.installed ? null : hint("VS Code is in App Center. Once installed, it starts with these limits."),
      h(
        "div",
        { class: "syn-field" },
        h("span", { class: "syn-field-value" }, `Recommended: ${limitsText(saved.defaults.admin)} for administrators, ${limitsText(saved.defaults.user)} for other users.`),
        useDefaults,
      ),
    ]),
    bar.el,
  );

  return {
    el,
    refresh: async () => {
      if (saving) return;
      const fresh = await ctx.api.get<VsCodeLimits>(PATH);
      if (saving) return;
      const edited = isDirty();
      saved = fresh;
      // What someone is typing stays; Reset shows the new values.
      if (edited) sync();
      else show(fresh);
    },
  };
}
