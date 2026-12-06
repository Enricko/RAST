// Control Panel → Hardware (docs/BROWSER-DESIGN.md §17.10): the devices that
// encode video, who uses them and which apps may. Overview (a tile per device,
// In use, Apps), a page per device, In use and Apps. Everything updates live:
// the monitor feeds the load, `hardware.changed`, `hardware.leases`,
// `hardware.grants` and `package.changed` re-read what changed.

import "./hardware.css";
import { ApiError, apiErrorMessage } from "../../core/api";
import { badge, switchControl } from "../../core/components";
import { h } from "../../core/dom";
import { relativeTime } from "../../core/format";
import { iconSvg } from "../../core/icons";
import { debounceTask, getRealtime } from "../../core/realtime";
import type { HardwareDevice, HardwareGrants, HardwareLease, HardwareLeases, HardwareReport, MonitorGpu, MonitorSnapshot } from "../../core/types";
import { confirmDialog, modal } from "../../core/ui";
import { parseGpus } from "../monitor/gpu";
import type { TabRenderContext } from "./common";
import {
  appsOnDevice,
  appsValue,
  checkedText,
  codecRows,
  defaultSlotsLabel,
  deviceTile,
  driverText,
  endsText,
  engineLoadText,
  grantSwitches,
  inUseValue,
  leaseLine,
  memoryText,
  monitorFor,
  parseGrants,
  parseLeases,
  parseReport,
  parseSlotsInput,
  slotsFieldValue,
  MAX_SLOTS,
} from "./hardware-view";
import { applyBar, emptyList, hint, panelSection, toolButton, valueRow } from "./panel";

const DEVICE_PREFIX = "device:";

interface Data {
  report: HardwareReport;
  leases: HardwareLeases;
  grants: HardwareGrants;
  gpus: MonitorGpu[];
}

export async function renderHardwareTab(tab: TabRenderContext): Promise<() => void> {
  const { ctx, host, actions } = tab;
  const open = tab.open ?? (() => undefined);
  let section = tab.section ?? "overview";
  let disposed = false;
  /** Slot text typed on a device page, kept while the page redraws. */
  let slotsDraft: { key: string; text: string } | null = null;
  /** Small updates (load, "Checked … ago") that follow the monitor and the clock. */
  let liveHooks: Array<() => void> = [];

  const [report, leases, grants, gpus] = await Promise.all([
    ctx.api.get<unknown>("/api/hardware").then(parseReport),
    ctx.api.get<unknown>("/api/hardware/leases").then(parseLeases),
    ctx.api.get<unknown>("/api/hardware/grants").then(parseGrants),
    ctx.api
      .get<MonitorSnapshot>("/api/monitor/snapshot")
      .then((s) => parseGpus(s.gpus))
      .catch(() => [] as MonitorGpu[]),
  ]);
  const data: Data = { report, leases, grants, gpus };

  const body = h("div", { class: "hw-page" });
  host.replaceChildren(body);

  // ---- Reading ------------------------------------------------------------------
  const readReport = async (): Promise<void> => {
    data.report = parseReport(await ctx.api.get<unknown>("/api/hardware"));
  };
  const readLeases = async (): Promise<void> => {
    data.leases = parseLeases(await ctx.api.get<unknown>("/api/hardware/leases"));
  };
  const readGrants = async (): Promise<void> => {
    data.grants = parseGrants(await ctx.api.get<unknown>("/api/hardware/grants"));
  };
  const reload = async (parts: Array<"report" | "leases" | "grants">): Promise<void> => {
    try {
      await Promise.all(parts.map((part) => (part === "report" ? readReport() : part === "leases" ? readLeases() : readGrants())));
    } catch {
      return; // the next event reads again
    }
    if (!disposed) draw();
  };

  const device = (key: string): HardwareDevice | undefined => data.leases.devices.find((d) => d.key === key);
  const leasesOn = (key: string): HardwareLease[] => data.leases.leases.filter((l) => l.device === key);

  // ---- Pieces ---------------------------------------------------------------------
  const go = (next: string): void => open("hardware", next);

  const backLink = (): HTMLElement =>
    h("button", { class: "hw-back", type: "button", onClick: () => go("overview") }, iconSvg("chevronLeft", 14), h("span", {}, "Hardware"));

  const tile = (icon: string, label: string, value: string, tone: "ok" | "off" | "warn", action: string, onClick: () => void): { el: HTMLElement; setValue: (text: string, tone: "ok" | "off" | "warn") => void } => {
    const valueEl = h("strong", { class: "hw-tile-value", title: value }, value);
    const el = h(
      "section",
      { class: `hw-tile is-${tone}` },
      h("span", { class: "hw-tile-icon" }, iconSvg(icon, 20)),
      h("span", { class: "hw-tile-label small muted" }, label),
      valueEl,
      h("button", { class: "btn btn-sm", type: "button", onClick }, action),
    );
    return {
      el,
      setValue: (text, next) => {
        valueEl.textContent = text;
        valueEl.title = text;
        el.className = `hw-tile is-${next}`;
      },
    };
  };

  const endLease = async (lease: HardwareLease): Promise<void> => {
    const ok = await confirmDialog({
      title: "End this encode",
      message: `${lease.app.name} is encoding ${leaseLine(lease)} for ${lease.user.displayName}. The app learns that it ended.`,
      confirmLabel: "End",
      danger: true,
      within: ctx.root,
    });
    if (!ok) return;
    try {
      await ctx.api.del(`/api/hardware/leases/${encodeURIComponent(lease.leaseId)}`);
    } catch (error) {
      // Already gone: the page shows it after the read.
      if (!(error instanceof ApiError && error.code === "unknown_lease")) ctx.toast.error(apiErrorMessage(error));
    }
    await reload(["leases", "grants"]);
  };

  const setGrant = async (appId: string, appName: string, key: string, label: string, allowed: boolean, count: number): Promise<boolean> => {
    if (!allowed && count > 0) {
      const ok = await confirmDialog({
        title: `Take ${label} back from ${appName}`,
        message: `${endsText(count)} on this device now.`,
        confirmLabel: "Take back",
        danger: true,
        within: ctx.root,
      });
      if (!ok) return false;
    }
    try {
      await ctx.api.put(`/api/hardware/grants/${encodeURIComponent(appId)}/${encodeURIComponent(key)}`, { allowed });
    } catch (error) {
      ctx.toast.error(apiErrorMessage(error));
      await reload(["grants", "leases"]);
      return false;
    }
    await reload(["grants", "leases"]);
    return true;
  };

  /** A switch for one app on one device; it settles back when the change is refused or cancelled. */
  const grantSwitch = (appId: string, appName: string, key: string, label: string, allowed: boolean, leaseCount: number, ariaLabel: string): HTMLElement => {
    const control = switchControl({ label: ariaLabel, checked: allowed });
    control.input.addEventListener("change", () => {
      const want = control.isChecked();
      control.input.disabled = true;
      void setGrant(appId, appName, key, label, want, leaseCount).then((done) => {
        if (!done && !disposed) {
          control.setChecked(!want);
          control.input.disabled = false;
        }
      });
    });
    // The label stays for screen readers; the row names what it is about.
    control.el.classList.add("hw-switch");
    return control.el;
  };

  const leaseRow = (lease: HardwareLease, withDevice: boolean): HTMLElement => {
    const where = withDevice ? (device(lease.device)?.label ?? lease.device) : null;
    return h(
      "div",
      { class: "hw-row" },
      h(
        "div",
        { class: "hw-row-main" },
        h("strong", { class: "hw-row-title" }, lease.app.name),
        h(
          "span",
          { class: "small muted" },
          [lease.user.displayName || lease.user.username, leaseLine(lease), where, `since ${relativeTime(lease.startedAt)}`.replace("since just now", "just now")].filter(Boolean).join(" · "),
        ),
      ),
      h("button", { class: "btn btn-sm", type: "button", onClick: () => void endLease(lease) }, "End"),
    );
  };

  // ---- Overview ------------------------------------------------------------------------
  const drawOverview = (): HTMLElement[] => {
    const tiles: HTMLElement[] = [];
    for (const d of data.leases.devices) {
      const mon = (): MonitorGpu | null => monitorFor(d, data.gpus);
      const view = deviceTile(d, mon());
      const t = tile(d.kind === "cpu" ? "activity" : "gpu", d.label, view.value, view.tone, "Details", () => go(DEVICE_PREFIX + d.key));
      liveHooks.push(() => {
        const next = device(d.key);
        if (!next) return;
        const v = deviceTile(next, monitorFor(next, data.gpus));
        t.setValue(v.value, v.tone);
      });
      tiles.push(t.el);
    }
    const used = data.leases.leases.length;
    tiles.push(tile("list", "In use", inUseValue(data.leases.leases), used ? "ok" : "off", "View", () => go("inuse")).el);
    const apps = appsValue(data.grants.apps, data.grants.devices);
    tiles.push(tile("apps", "Apps", apps, apps === "Choose apps" ? "off" : "ok", "Manage", () => go("apps")).el);
    const notes: Array<HTMLElement | null> = [
      data.report.probe.skipping.length ? hint("Devices in use keep their results while the scan runs.") : null,
      !["done", "waiting"].includes(data.report.probe.state) && data.report.probe.message ? hint(data.report.probe.message) : null,
    ];
    return [h("div", { class: "hw-tiles" }, ...tiles), ...notes.filter((n): n is HTMLElement => n !== null)];
  };

  // ---- Header actions (Overview) --------------------------------------------------------
  const rescanButton = toolButton("Rescan", () => void rescan());
  const checked = h("span", { class: "hw-checked small muted" });
  const paintChecked = (): void => {
    checked.textContent = checkedText(data.report.scannedAt, data.report.scanning);
    rescanButton.disabled = data.report.scanning;
  };

  const rescan = async (): Promise<void> => {
    rescanButton.disabled = true;
    try {
      data.report = parseReport(await ctx.api.post<unknown>("/api/hardware/rescan"));
      paintChecked();
      if (!disposed) draw();
    } catch (error) {
      paintChecked();
      if (error instanceof ApiError && error.code === "in_use") {
        modal({
          title: "Encoders are in use",
          body: h("p", { class: "confirm-message" }, error.message),
          within: ctx.root,
          actions: [
            { label: "Close", variant: "ghost", onClick: (close) => close() },
            { label: "Show in use", variant: "primary", onClick: (close) => (close(), go("inuse")) },
          ],
        });
      } else {
        ctx.toast.error(apiErrorMessage(error));
      }
    }
  };

  // ---- Device page ------------------------------------------------------------------------
  const drawDevice = (key: string): HTMLElement[] => {
    const d = device(key);
    if (!d) {
      return [backLink(), emptyList("This device is no longer here. Choose another from Hardware.")];
    }
    const gpu = data.report.gpus.find((g) => g.pciAddress === d.key);
    const mon = (): MonitorGpu | null => monitorFor(d, data.gpus);

    const load = h("span", {}, engineLoadText(d, mon()));
    const memory = h("span", {}, memoryText(mon()));
    liveHooks.push(() => {
      const now = device(d.key) ?? d;
      load.textContent = engineLoadText(now, monitorFor(now, data.gpus));
      memory.textContent = memoryText(monitorFor(now, data.gpus));
    });

    const details: Node[] = [];
    if (d.kind === "gpu") {
      details.push(valueRow("Driver", driverText(gpu)), valueRow("PCI address", h("span", { class: "mono" }, d.key)));
      details.push(valueRow("Render node", gpu?.renderNode ? h("span", { class: "mono" }, gpu.renderNode.startsWith("/") ? gpu.renderNode : `/dev/dri/${gpu.renderNode}`) : "None"));
      details.push(valueRow("Video engine load", load), valueRow("Memory", memory));
    } else if (d.kind === "v4l2") {
      details.push(valueRow("Node", h("span", { class: "mono" }, `/dev/${d.key}`)));
    } else {
      details.push(valueRow("Kind", "Software encoding on the CPU"));
    }

    const rows = codecRows(d, data.report.video);
    // One hint per distinct text: a missing driver package is the same advice for every codec.
    const shown = new Set<string>();
    const hintFor = (text: string | null): string | null => {
      if (!text || shown.has(text)) return null;
      shown.add(text);
      return text;
    };
    const encodes = rows.length
      ? h(
          "div",
          { class: "hw-codecs" },
          ...rows.map((r) => {
            const note = hintFor(r.hint);
            return h(
              "div",
              { class: `hw-codec${r.confirmed ? "" : " is-missing"}` },
              h("span", { class: "hw-codec-text mono" }, r.text),
              r.confirmed ? badge("Works", "ok") : badge("Needs a package", "warn"),
              note ? h("span", { class: "hw-codec-hint small muted" }, note) : null,
            );
          }),
        )
      : null;
    const messageText = hintFor(d.message);
    const messageHint = messageText ? hint(messageText) : null;

    // At once
    const input = h("input", {
      class: "input syn-number hw-slots",
      type: "text",
      inputMode: "numeric",
      placeholder: defaultSlotsLabel(d.slotsDefault),
      ariaLabel: "Encodes at once",
      autocomplete: "off",
      spellcheck: false,
    }) as HTMLInputElement;
    const saved = slotsFieldValue(d);
    input.value = slotsDraft && slotsDraft.key === d.key ? slotsDraft.text : saved;
    const error = h("span", { class: "hw-field-error small", role: "alert" });
    const bar = applyBar({
      onReset: () => {
        input.value = saved;
        slotsDraft = null;
        sync();
      },
      onApply: async () => {
        const parsed = parseSlotsInput(input.value, d.slotsDefault);
        if (!parsed.ok) return;
        try {
          const next = parseLeases({ devices: [await ctx.api.put<unknown>(`/api/hardware/devices/${encodeURIComponent(d.key)}/slots`, { slots: parsed.slots })] }).devices[0];
          slotsDraft = null;
          if (next) data.leases.devices = data.leases.devices.map((x) => (x.key === next.key ? next : x));
          if (!disposed) draw();
        } catch (e) {
          error.textContent = apiErrorMessage(e);
        }
      },
    });
    const sync = (): void => {
      const parsed = parseSlotsInput(input.value, d.slotsDefault);
      error.textContent = parsed.ok ? "" : parsed.error;
      const same = input.value.trim() === saved;
      bar.setDirty(parsed.ok && !same);
      slotsDraft = same ? null : { key: d.key, text: input.value };
    };
    input.addEventListener("input", sync);
    input.addEventListener("keydown", (event) => {
      if (event.key === "Enter") {
        event.preventDefault();
        (bar.el.querySelector(".btn-primary") as HTMLButtonElement | null)?.click();
      }
    });
    sync();

    const appsList = data.grants.apps.length
      ? h(
          "div",
          { class: "hw-switches" },
          ...data.grants.apps.map((app) =>
            h(
              "div",
              { class: "hw-row" },
              h("div", { class: "hw-row-main" }, h("strong", { class: "hw-row-title" }, app.name), h("span", { class: "small muted" }, app.running ? "Running" : "Stopped")),
              grantSwitch(app.appId, app.name, d.key, d.label, app.devices.includes(d.key), leasesOn(d.key).filter((l) => l.app.id === app.appId).length, `${app.name} may use ${d.label}`),
            ),
          ),
        )
      : emptyList("Apps with a server program appear here");

    const mine = leasesOn(d.key);
    const allowed = appsOnDevice(d.key, data.grants.apps).length;
    return [
      backLink(),
      h("h3", { class: "hw-device-title" }, d.label),
      panelSection("Device", details),
      panelSection("Encodes", [encodes, messageHint, rows.length === 0 && !messageText ? hint("No encode was confirmed on this device yet.") : null]),
      panelSection("At once", [
        h(
          "div",
          { class: "syn-field" },
          h("span", { class: "syn-field-label" }, "Encodes at once"),
          h("span", { class: "syn-field-control" }, input, h("span", { class: "syn-unit muted" }, `0 to ${MAX_SLOTS}`)),
        ),
        error,
        hint(`Each 1080p 60 fps encode takes one. ${d.used} of ${d.slots} in use.`),
        bar.el,
      ]),
      panelSection(`Apps (${allowed} allowed)`, [appsList]),
      panelSection("In use", [mine.length ? h("div", { class: "hw-list" }, ...mine.map((l) => leaseRow(l, false))) : hint("All free")]),
    ];
  };

  // ---- In use ------------------------------------------------------------------------------------
  const drawInUse = (): HTMLElement[] => [
    backLink(),
    panelSection("In use", [data.leases.leases.length ? h("div", { class: "hw-list" }, ...data.leases.leases.map((l) => leaseRow(l, true))) : emptyList("All free")]),
  ];

  // ---- Apps ----------------------------------------------------------------------------------------
  const drawApps = (): HTMLElement[] => {
    const list = data.grants.apps.length
      ? h(
          "div",
          { class: "hw-list" },
          ...data.grants.apps.map((app) => {
            const switches = grantSwitches(app, data.grants.devices, data.leases.leases);
            return h(
              "div",
              { class: "hw-app" },
              h(
                "div",
                { class: "hw-app-head" },
                h("strong", { class: "hw-row-title" }, app.name),
                badge(app.running ? "Running" : "Stopped", app.running ? "ok" : "neutral"),
              ),
              h(
                "div",
                { class: "hw-switches" },
                ...switches.map((s) =>
                  h(
                    "div",
                    { class: "hw-switch-row" },
                    h("span", { class: "hw-switch-label" }, s.label),
                    grantSwitch(app.appId, app.name, s.key, s.label, s.allowed, s.leases, `${app.name} may use ${s.label}`),
                  ),
                ),
              ),
            );
          }),
        )
      : emptyList("Apps with a server program appear here");
    return [backLink(), panelSection("Apps", [hint("Choose the devices each app may use for video encoding."), list])];
  };

  // ---- Drawing ----------------------------------------------------------------------------------------
  function draw(): void {
    liveHooks = [];
    const scroll = host.scrollTop;
    const focused = document.activeElement instanceof HTMLInputElement && body.contains(document.activeElement) ? document.activeElement.classList.contains("hw-slots") : false;
    actions.replaceChildren(...(section === "overview" || !section ? [checked, rescanButton] : []));
    paintChecked();
    let blocks: HTMLElement[];
    if (section.startsWith(DEVICE_PREFIX)) blocks = drawDevice(section.slice(DEVICE_PREFIX.length));
    else if (section === "inuse") blocks = drawInUse();
    else if (section === "apps") blocks = drawApps();
    else blocks = drawOverview();
    body.replaceChildren(...blocks);
    host.scrollTop = scroll;
    if (focused) (body.querySelector(".hw-slots") as HTMLInputElement | null)?.focus();
  }
  draw();

  // ---- Live ----------------------------------------------------------------------------------------------
  const realtime = getRealtime(ctx.events);
  const readAll = debounceTask(() => void reload(["report", "leases", "grants"]), 400);
  const readLeasesSoon = debounceTask(() => void reload(["leases", "grants"]), 250);
  const readGrantsSoon = debounceTask(() => void reload(["grants", "leases"]), 250);
  const paintLive = (): void => {
    for (const hook of liveHooks) hook();
    paintChecked();
  };
  const stops = [
    realtime.on<MonitorSnapshot>("monitor", (snapshot) => {
      data.gpus = parseGpus(snapshot?.gpus);
      paintLive();
    }),
    realtime.on("hardware.changed", () => readAll.run()),
    realtime.on("hardware.leases", () => readLeasesSoon.run()),
    realtime.on("hardware.grants", () => readGrantsSoon.run()),
    realtime.on("package.changed", () => readGrantsSoon.run()),
    realtime.onResync(() => readAll.run()),
  ];
  const clock = window.setInterval(paintChecked, 30_000);

  return () => {
    disposed = true;
    window.clearInterval(clock);
    readAll.cancel();
    readLeasesSoon.cancel();
    readGrantsSoon.cancel();
    for (const stop of stops) stop();
  };
}
