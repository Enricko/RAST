// Control Panel → Settings → App resources: how much memory and how many
// processor cores each person's apps may use (VS Code, the Android phone,
// Terminal, App Center apps and their browser sessions), for administrators
// and for everyone else, or no limit (the default, as on a desktop computer).
// The server gives the new limits to VS Codes and phones that run at once;
// less memory waits until they start again, so what runs in them goes on.

import { apiErrorMessage } from "../../core/api";
import { h } from "../../core/dom";
import type { TabRenderContext } from "./common";
import { applyBar, checkOption, hint, numberField, panelSection } from "./panel";

/** `null`: no limit. */
export interface Limits {
  memoryMb: number | null;
  cpus: number | null;
}

export interface Host {
  memoryMb: number;
  cpus: number;
}

export interface LimitPair {
  admin: Limits;
  user: Limits;
}

export interface AppResources extends LimitPair {
  defaults: LimitPair;
  minMemoryMb: number;
  host: Host;
  applied?: { now: number; later: number; failed: number };
}

const PATH = "/api/settings/app-resources";

/** Whole gigabytes, as the page shows and takes them. */
export function toGb(memoryMb: number): number {
  return Math.max(1, Math.floor(memoryMb / 1024));
}

/** Gigabytes as the page shows them; `null`: no limit. */
const shownGb = (memoryMb: number | null): number | null => (memoryMb === null ? null : toGb(memoryMb));

/** The limits a person typed (`null`: no limit); a value left as it was is
 * sent back exactly. */
export function typedLimits(saved: Limits, gb: number | null, cpus: number | null): Limits {
  if (gb === null) return { memoryMb: null, cpus };
  return { memoryMb: saved.memoryMb !== null && gb === toGb(saved.memoryMb) ? saved.memoryMb : gb * 1024, cpus };
}

/** What is wrong with the typed numbers, or null. No limit is always fine. */
export function limitsError(who: string, gb: number | null, cpus: number | null, host: Host, minMemoryMb: number): string | null {
  const least = toGb(minMemoryMb);
  const most = toGb(host.memoryMb);
  if (gb !== null && (!Number.isInteger(gb) || gb < least || gb > most)) return `${who}: memory is between ${least} and ${most} GB on this server, or no limit.`;
  if (cpus !== null && (!Number.isInteger(cpus) || cpus < 1 || cpus > host.cpus)) return `${who}: choose between 1 and ${host.cpus} cores, or no limit.`;
  return null;
}

/** What saving did, in one line. */
export function appliedMessage(applied: AppResources["applied"]): string {
  if (!applied || applied.now + applied.later + applied.failed === 0) return "Saved. Apps start with these limits.";
  if (applied.failed) return "Saved. Some running apps get these limits the next time they start.";
  if (applied.later) return "Saved. The lower memory limit applies the next time each app starts.";
  return "Saved. Running apps use these limits now.";
}

const coresText = (cpus: number): string => `${cpus} ${cpus === 1 ? "core" : "cores"}`;
const hostText = (host: Host): string => `${toGb(host.memoryMb)} GB and ${coresText(host.cpus)}`;

/** Limits in a few words. */
export function limitsText(limits: Limits): string {
  if (limits.memoryMb === null && limits.cpus === null) return "no limit";
  const memory = limits.memoryMb === null ? "no memory limit" : `${toGb(limits.memoryMb)} GB`;
  const cpus = limits.cpus === null ? "all cores" : coresText(limits.cpus);
  return `${memory} and ${cpus}`;
}

/** The page's body, and what reads the server's values again. */
export async function renderAppResources(tab: TabRenderContext): Promise<{ el: HTMLElement; refresh: () => Promise<void> }> {
  const { ctx } = tab;
  let saved = await ctx.api.get<AppResources>(PATH);
  let saving = false;

  const alert = h("div", { class: "banner banner-error", hidden: true, role: "alert" });
  const showError = (text: string | null): void => {
    alert.hidden = !text;
    alert.textContent = text ?? "";
    if (text) alert.scrollIntoView({ block: "nearest" });
  };

  const group = (who: string, limits: Limits) => {
    // What the boxes show when a limit is turned on.
    const startGb = (): number => Math.min(8, toGb(saved.host.memoryMb));
    const startCpus = (): number => Math.min(2, saved.host.cpus);
    const memory = numberField({
      label: "Memory",
      value: limits.memoryMb === null ? startGb() : toGb(limits.memoryMb),
      min: toGb(saved.minMemoryMb),
      max: toGb(saved.host.memoryMb),
      unit: "GB",
      onInput: () => sync(),
    });
    const cpus = numberField({
      label: "Processor cores",
      value: limits.cpus ?? startCpus(),
      min: 1,
      max: saved.host.cpus,
      unit: `of ${saved.host.cpus}`,
      onInput: () => sync(),
    });
    const noMemoryLimit = checkOption({
      label: "No memory limit",
      checked: limits.memoryMb === null,
      onChange: (on) => {
        memory.setDisabled(on);
        sync();
      },
    });
    const noCpuLimit = checkOption({
      label: "Use all cores",
      checked: limits.cpus === null,
      onChange: (on) => {
        cpus.setDisabled(on);
        sync();
      },
    });
    memory.setDisabled(limits.memoryMb === null);
    cpus.setDisabled(limits.cpus === null);
    memory.input.setAttribute("aria-label", `${who}: memory in GB`);
    cpus.input.setAttribute("aria-label", `${who}: processor cores`);
    noMemoryLimit.input.setAttribute("aria-label", `${who}: no memory limit`);
    noCpuLimit.input.setAttribute("aria-label", `${who}: use all cores`);
    // An empty box is not zero.
    const read = (input: HTMLInputElement): number => (input.value.trim() ? Number(input.value) : Number.NaN);
    return {
      nodes: [noMemoryLimit.el, memory.el, noCpuLimit.el, cpus.el],
      gb: (): number | null => (noMemoryLimit.input.checked ? null : read(memory.input)),
      cpus: (): number | null => (noCpuLimit.input.checked ? null : read(cpus.input)),
      set: (next: Limits) => {
        noMemoryLimit.input.checked = next.memoryMb === null;
        noCpuLimit.input.checked = next.cpus === null;
        memory.setDisabled(next.memoryMb === null);
        cpus.setDisabled(next.cpus === null);
        if (next.memoryMb !== null) memory.input.value = String(toGb(next.memoryMb));
        if (next.cpus !== null) cpus.input.value = String(next.cpus);
      },
    };
  };
  const admin = group("Administrators", saved.admin);
  const user = group("Other users", saved.user);

  const isDirty = (): boolean =>
    admin.gb() !== shownGb(saved.admin.memoryMb) ||
    admin.cpus() !== saved.admin.cpus ||
    user.gb() !== shownGb(saved.user.memoryMb) ||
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
        saved = await ctx.api.put<AppResources>(PATH, {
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
    "Use defaults",
  );

  const el = h(
    "div",
    {},
    alert,
    panelSection("Administrators", admin.nodes),
    panelSection("Other users", user.nodes),
    panelSection("About these limits", [
      hint(
        `The most each of one person's apps may use, with everything that runs in it: VS Code with its terminals and builds, the Android phone, Terminal, and App Center apps with their browser sessions. An app's own server is shared by everyone, so it gets the larger of the two. This server has ${hostText(saved.host)}; several people share them. With no limit, apps use what they need, as on a desktop computer.`,
      ),
      hint("VS Code and the Android phone get more memory and a change of cores at once, and running work goes on; less memory applies the next time they start. Terminal gets them with its next window, and other apps the next time they start."),
      h(
        "div",
        { class: "syn-field" },
        h("span", { class: "syn-field-value" }, `Defaults: ${limitsText(saved.defaults.admin)} for administrators, ${limitsText(saved.defaults.user)} for other users.`),
        useDefaults,
      ),
    ]),
    bar.el,
  );

  return {
    el,
    refresh: async () => {
      if (saving) return;
      const fresh = await ctx.api.get<AppResources>(PATH);
      if (saving) return;
      const edited = isDirty();
      saved = fresh;
      // What someone is typing stays; Reset shows the new values.
      if (edited) sync();
      else show(fresh);
    },
  };
}
