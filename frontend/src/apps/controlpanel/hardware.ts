// Control Panel → Hardware (docs/BROWSER-DESIGN.md §17.10): the devices that
// encode video, who uses them and which apps may, in the NAS style of Control
// Panel → Network and Security. Tabs General, Devices, In use and Apps; each
// says in plain words what it is for. Missing encoder software installs from
// the page (POST /api/hardware/install, followed as a job). Everything
// updates live: the monitor feeds the load, `hardware.changed`,
// `hardware.leases`, `hardware.sessions`, `hardware.grants` and
// `package.changed` re-read what changed, and `job.*` events follow an
// install. Browser sessions (§18): a "Browser sessions" switch per app under
// Apps, running sessions with End under In use, and what a session needs
// (with Install) under General.

import "./hardware.css";
import { ApiError, apiErrorMessage } from "../../core/api";
import { badge, banner, switchControl } from "../../core/components";
import { h } from "../../core/dom";
import { formatTime, relativeTime } from "../../core/format";
import { iconSvg } from "../../core/icons";
import { debounceTask, getRealtime } from "../../core/realtime";
import type {
  HardwareDevice,
  HardwareGrants,
  HardwareInstall,
  HardwareInstallPackage,
  HardwareLease,
  HardwareLeases,
  HardwareReport,
  HardwareSession,
  HardwareSessions,
  MonitorGpu,
  MonitorSnapshot,
} from "../../core/types";
import { confirmDialog, modal } from "../../core/ui";
import { parseGpus } from "../monitor/gpu";
import type { TabRenderContext } from "./common";
import {
  appsValue,
  checkedText,
  codecLabel,
  codecRows,
  defaultSlotsLabel,
  deviceStatus,
  deviceTitle,
  deviceType,
  driverText,
  endsSessionsText,
  endsText,
  engineLoadText,
  grantSwitches,
  inUseValue,
  installErrorText,
  installFor,
  leaseLine,
  manualNeeds,
  MANUAL_TEXT,
  MAX_SLOTS,
  memoryText,
  monitorFor,
  needsLine,
  nvidiaDownloadText,
  nvidiaFallbackText,
  needName,
  packageLine,
  parseGrants,
  parseLeases,
  parseReport,
  parseSessions,
  parseSlotsInput,
  ranFor,
  readyValue,
  REQUIREMENT_WORDS,
  requirementState,
  repositoryLine,
  repositoryOff,
  RESTART_HELPER_TEXT,
  sessionHelperText,
  sessionLine,
  SESSIONS_INTRO_TEXT,
  SESSIONS_SWITCH_TEXT,
  slotsFieldValue,
  systemNote,
  systemText,
  usesNvidiaDownload,
  ENGINE_SWITCH_TEXT,
  WEB_APPS_SWITCH_TEXT,
  type CodecRow,
} from "./hardware-view";
import { emptyList, hint, liveLabel, panelSection, tabStrip, toolButton, valueRow } from "./panel";

const TABS = [
  { id: "general", label: "General" },
  { id: "devices", label: "Devices" },
  { id: "inuse", label: "In use" },
  { id: "apps", label: "Apps" },
];

interface Data {
  report: HardwareReport;
  leases: HardwareLeases;
  grants: HardwareGrants;
  sessions: HardwareSessions;
  gpus: MonitorGpu[];
}

interface JobEvent {
  id?: string;
  message?: string;
  error?: string;
}

/** Older links name the pages differently (`overview`, `device:<key>`). */
function tabFor(section: string | undefined): string {
  if (section && TABS.some((t) => t.id === section)) return section;
  if (section?.startsWith("device:")) return "devices";
  return "general";
}

export async function renderHardwareTab(tab: TabRenderContext): Promise<() => void> {
  const { ctx, host, actions } = tab;
  let current = tabFor(tab.section);
  let disposed = false;
  /** Videos-at-once text typed on a device, kept while the page redraws. */
  let slotsDraft: { key: string; text: string } | null = null;
  /** Small updates (load, "Checked … ago") that follow the monitor and the clock. */
  let liveHooks: Array<() => void> = [];
  /** Installs this page started: package → job id. */
  const started = new Map<string, string>();
  const jobLines = new Map<string, string>();
  let installError: { title: string; message: string } | null = null;

  const [report, leases, grants, sessions, gpus] = await Promise.all([
    ctx.api.get<unknown>("/api/hardware").then(parseReport),
    ctx.api.get<unknown>("/api/hardware/leases").then(parseLeases),
    ctx.api.get<unknown>("/api/hardware/grants").then(parseGrants),
    // A server without browser sessions has no such route: the page then shows none.
    ctx.api
      .get<unknown>("/api/hardware/sessions")
      .then(parseSessions)
      .catch(() => parseSessions(null)),
    ctx.api
      .get<MonitorSnapshot>("/api/monitor/snapshot")
      .then((s) => parseGpus(s.gpus))
      .catch(() => [] as MonitorGpu[]),
  ]);
  const data: Data = { report, leases, grants, sessions, gpus };

  const checkedLabel = liveLabel();
  actions.replaceChildren(checkedLabel);
  const body = h("div", { class: "syn-body" });
  const strip = tabStrip(TABS, current, (id) => setTab(id));
  host.replaceChildren(h("div", { class: "syn-page" }, strip.el, body));

  function setTab(id: string): void {
    current = id;
    strip.set(id);
    ctx.saveState({ tab: "hardware", section: id });
    draw();
  }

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
  const readSessions = async (): Promise<void> => {
    data.sessions = parseSessions(await ctx.api.get<unknown>("/api/hardware/sessions"));
  };
  const reload = async (parts: Array<"report" | "leases" | "grants" | "sessions">): Promise<void> => {
    const read = { report: readReport, leases: readLeases, grants: readGrants, sessions: readSessions };
    try {
      await Promise.all(parts.map((part) => read[part]()));
    } catch {
      return; // the next event reads again
    }
    if (!disposed) draw();
  };

  const device = (key: string): HardwareDevice | undefined => data.leases.devices.find((d) => d.key === key);
  const leasesOn = (key: string): HardwareLease[] => data.leases.leases.filter((l) => l.device === key);
  const sessionsOf = (appId: string): HardwareSession[] => data.sessions.sessions.filter((x) => x.app.id === appId);
  /** Browser sessions matter once an app declares them or one is running. */
  const sessionsShown = (): boolean => data.grants.apps.some((a) => a.sessions !== null) || data.sessions.sessions.length > 0;
  const labelOf = (key: string): string => {
    const d = device(key);
    return d ? deviceTitle(d) : key === "cpu" ? "Processor (CPU)" : key;
  };

  // ---- Installs -------------------------------------------------------------------
  const suggestion = (name: string): HardwareInstall | undefined => data.report.install.find((i) => i.package === name);
  const jobOf = (name: string): string | null => suggestion(name)?.jobId ?? started.get(name) ?? null;
  const installing = (name: string): boolean => Boolean(suggestion(name)?.installing) || started.has(name);
  const anyBusy = (): boolean => data.report.scanning || data.report.install.some((i) => i.installing) || started.size > 0;

  const startInstall = async (pkg: HardwareInstallPackage & { package: string }): Promise<void> => {
    installError = null;
    try {
      const { jobId } = await ctx.api.post<{ jobId: string }>("/api/hardware/install", { package: pkg.package });
      started.set(pkg.package, jobId);
    } catch (error) {
      const code = error instanceof ApiError ? error.code : "";
      installError = { title: "The install did not start", message: installErrorText(code, apiErrorMessage(error), suggestion(pkg.package)?.repository ?? pkg.repository) };
    }
    await reload(["report"]);
    if (!disposed) draw();
  };

  /** An Install button, or the install's live progress while it runs. Nothing when this system has no package for the need. */
  const installControl = (pkg: HardwareInstallPackage): HTMLElement | null => {
    const name = pkg.package;
    if (!name && pkg.manual) return link(`Get ${pkg.manual.name}`, pkg.manual.url);
    if (!name) return null;
    if (installing(name)) {
      const jobId = jobOf(name);
      return h(
        "span",
        { class: "syn-install hw-install", role: "status", ariaLive: "polite" },
        h("span", { class: "spinner" }),
        h(
          "span",
          { class: "syn-install-text" },
          h("strong", {}, `Installing ${needName(pkg)}…`),
          h("span", { class: "small muted", dataset: jobId ? { jobLine: jobId } : {} }, (jobId && jobLines.get(jobId)) || "Starting…"),
        ),
      );
    }
    const button = h("button", { class: "btn btn-primary btn-sm", type: "button", ariaLabel: `Install ${needName(pkg)}`, onClick: () => void startInstall({ ...pkg, package: name }) }, iconSvg("download", 14), "Install") as HTMLButtonElement;
    button.disabled = anyBusy() || repositoryOff(pkg);
    if (repositoryOff(pkg)) button.title = `Turn on ${pkg.repository!.name} first`;
    else if (button.disabled) button.title = "An install or a scan is running";
    return button;
  };

  const link = (text: string, url: string): HTMLElement =>
    h("a", { href: url, target: "_blank", rel: "noopener noreferrer" }, text);

  /** The plain lines under a need: repository to turn on, what NVIDIA's download does, its license. Each line shows once. */
  const installNotes = (installs: readonly HardwareInstallPackage[], shown: Set<string>): HTMLElement[] => {
    const notes: HTMLElement[] = [];
    const add = (key: string, make: () => HTMLElement): void => {
      if (shown.has(key)) return;
      shown.add(key);
      notes.push(make());
    };
    for (const i of installs) {
      if (!i.package && i.manual) {
        const m = i.manual;
        add(`manual:${i.need ?? i.upstream}`, () => hint(`On this system ${m.name} comes from its own download page; install it there and this page picks it up by itself.`));
      } else if (!i.package) add(`manual:${i.need ?? i.upstream}`, () => hint(MANUAL_TEXT));
      if (i.repository && repositoryOff(i)) {
        const repo = i.repository;
        add(`repo:${repo.id}`, () => hint(`${repositoryLine(repo)}, then use Rescan. `, repo.url ? link("How to", repo.url) : ""));
      }
      if (i.source === "nvidia") add(`nvidia:${i.version}`, () => hint(nvidiaDownloadText(i)));
      if (i.fallback === "nvidia") add(`fallback:${i.manager}:${i.version}`, () => hint(nvidiaFallbackText(i)));
      if (usesNvidiaDownload(i) && i.licenseUrl) {
        const url = i.licenseUrl;
        add(`license:${url}`, () => hint("NVIDIA's license applies. ", link("Read the license", url)));
      }
    }
    return notes;
  };

  // ---- Pieces ---------------------------------------------------------------------
  const endLease = async (lease: HardwareLease): Promise<void> => {
    const ok = await confirmDialog({
      title: "End this video encode",
      message: `${lease.app.name} is encoding ${leaseLine(lease)} for ${lease.user.displayName}. The app learns that it ended and usually starts a new one.`,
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

  const endSession = async (session: HardwareSession): Promise<void> => {
    const ok = await confirmDialog({
      title: "End this browser session",
      message: `${session.app.name} has a ${session.browser || "browser"} open for ${session.user.displayName}. Ending it closes that browser and its pages. The saved profile stays, and the app learns that an administrator ended the session.`,
      confirmLabel: "End",
      danger: true,
      within: ctx.root,
    });
    if (!ok) return;
    try {
      await ctx.api.del(`/api/hardware/sessions/${encodeURIComponent(session.sessionId)}`);
    } catch (error) {
      // Already gone: the page shows it after the read.
      if (!(error instanceof ApiError && error.code === "unknown_session")) ctx.toast.error(apiErrorMessage(error));
    }
    await reload(["sessions", "leases", "grants"]);
  };

  const setGrant = async (appId: string, appName: string, key: string, label: string, allowed: boolean, count: number): Promise<boolean> => {
    if (!allowed && count > 0) {
      const ok = await confirmDialog({
        title: `Turn off ${label} for ${appName}`,
        message: key === "sessions" ? `${endsSessionsText(count)} of ${appName} now. People see their browser close.` : `${endsText(count)} on this device now.`,
        confirmLabel: "Turn off",
        danger: true,
        within: ctx.root,
      });
      if (!ok) return false;
    }
    try {
      await ctx.api.put(`/api/hardware/grants/${encodeURIComponent(appId)}/${encodeURIComponent(key)}`, { allowed });
    } catch (error) {
      ctx.toast.error(apiErrorMessage(error));
      await reload(["grants", "leases", "sessions"]);
      return false;
    }
    await reload(["grants", "leases", "sessions"]);
    return true;
  };

  /** A switch for one app on one device; it settles back when the change is refused or cancelled. */
  const grantSwitch = (appId: string, appName: string, key: string, label: string, allowed: boolean, leaseCount: number): HTMLElement => {
    const control = switchControl({ label: `${appName} may use ${label}`, checked: allowed });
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

  // ---- Browser sessions ----------------------------------------------------------------
  /** One running session: account, app, browser, encoder, size, sound and how long it has run, with End. */
  const sessionRow = (session: HardwareSession): HTMLElement => {
    const ran = h("span", {}, ranFor(session.startedAt));
    liveHooks.push(() => (ran.textContent = ranFor(session.startedAt)));
    return valueRow(
      session.app.name,
      h("span", { class: "hw-need" }, h("span", {}, `${session.user.displayName || session.user.username} · `, sessionLine(session)), h("span", { class: "small muted" }, "Running for ", ran)),
      toolButton("End", () => void endSession(session)),
    );
  };

  /** What a browser session needs: each part Ready or Not installed, with Install (or a link) for what is missing. */
  const sessionRequirements = (): HTMLElement => {
    const req = data.sessions.requirements;
    const helperText = sessionHelperText(req.helper);
    const shown = new Set<string>();
    const rows: Array<HTMLElement | null> = [
      hint(
        "Each browser session needs these parts on the server. Install what is missing here and the server checks again by itself.",
      ),
      valueRow(
        "Browser sessions",
        req.ready ? "Ready to start" : req.helper === "ok" ? "Waiting for the parts below" : "Waiting for the helper",
        null,
      ),
      valueRow("Running now", `${data.sessions.limits.running} of ${data.sessions.limits.perServer}`),
    ];
    if (helperText) rows.push(hint(helperText));
    for (const row of req.rows) {
      const words = REQUIREMENT_WORDS[row.key];
      const install = row.state === "missing" ? installFor(row, data.report) : null;
      const value = h(
        "span",
        { class: "hw-need" },
        h("span", { class: row.state === "missing" ? "hw-needs" : "" }, requirementState(row)),
        row.state === "missing" && install ? h("span", { class: "small muted" }, packageLine(install)) : null,
      );
      rows.push(valueRow(words.label, value, install ? installControl(install) : null), hint(words.why));
      if (row.state === "missing") {
        if (install) rows.push(...installNotes([install], shown));
        else if (row.message) rows.push(hint(row.message));
      }
    }
    return panelSection("Browser sessions", rows);
  };

  const rescan = async (): Promise<void> => {
    try {
      data.report = parseReport(await ctx.api.post<unknown>("/api/hardware/rescan"));
      if (!disposed) draw();
    } catch (error) {
      if (!disposed) draw();
      if (error instanceof ApiError && error.code === "in_use") {
        modal({
          title: "Encoders are in use",
          body: h("p", { class: "confirm-message" }, error.message),
          within: ctx.root,
          actions: [
            { label: "Close", variant: "ghost", onClick: (close) => close() },
            { label: "Show in use", variant: "primary", onClick: (close) => (close(), setTab("inuse")) },
          ],
        });
      } else {
        ctx.toast.error(apiErrorMessage(error));
      }
    }
  };

  // ---- General ----------------------------------------------------------------------
  const suggestionText = (s: HardwareInstall): string => {
    const parts = new Map<string, Set<string>>();
    for (const fix of s.fixes.filter((f) => f.direction === "encode")) {
      const where = fix.pciAddress ? labelOf(fix.pciAddress) : fix.device === "cpu" ? "Processor (CPU)" : fix.device;
      const codecs = parts.get(where) ?? new Set<string>();
      codecs.add(codecLabel(fix.codec));
      parts.set(where, codecs);
    }
    return [...parts].map(([where, codecs]) => `${[...codecs].join(", ")} on ${where}`).join(" · ");
  };

  const generalTab = (): HTMLElement[] => {
    const { ready, text } = readyValue(data.leases.devices);
    const checked = h("span", {});
    const button = toolButton("Rescan", () => void rescan());
    liveHooks.push(() => {
      checked.textContent = checkedText(data.report.scannedAt, data.report.scanning);
      button.disabled = data.report.scanning || data.report.install.some((i) => i.installing);
    });
    liveHooks[liveHooks.length - 1]!();
    // Only what encoders need is offered here; decoding libraries are not part of this page.
    const missing = data.report.install.filter((s) => s.fixes.some((f) => f.direction === "encode"));
    const manual = manualNeeds(data.report.video);
    const helperOld = missing.length === 0 && data.report.video.some((r) => r.direction === "encode" && !r.confirmed && r.hint && !r.install);
    const notes: Array<HTMLElement | null> = [
      data.report.probe.skipping.length ? hint("Devices in use keep their results while the scan runs.") : null,
      !["done", "waiting"].includes(data.report.probe.state) && data.report.probe.message ? hint(data.report.probe.message) : null,
    ];
    const shown = new Set<string>();
    const needRow = (s: HardwareInstallPackage, where: string): HTMLElement =>
      valueRow(
        needsLine(s),
        h("span", { class: "hw-need" }, where ? h("span", {}, where) : null, h("span", { class: "small muted" }, packageLine(s))),
        installControl(s),
      );
    return [
      panelSection("General", [
        hint(
          "Apps such as RAST Browser show video by encoding it. An encoder is part of a graphics card (GPU) or the processor (CPU). Here you see the encoders this server has, choose which apps may use each one, and see what is using them now.",
        ),
        valueRow("Server system", systemText(data.report.system)),
        hint(systemNote(data.report.system)),
        valueRow("Encoders ready", h("span", {}, String(ready), h("span", { class: "muted" }, ` of ${text}`))),
        valueRow("In use now", inUseValue(data.leases.leases)),
        valueRow("Apps allowed", appsValue(data.grants.apps, data.grants.devices)),
        valueRow("Last checked", checked, button),
        hint("Rescan tests each encoder again. Use it after installing a driver or changing hardware."),
        ...notes,
      ]),
      missing.length || manual.length || helperOld
        ? panelSection("Missing software", [
            hint("Some encoders need software that is not installed yet. Install it here and the server checks the encoders again by itself."),
            // Each need carries its own lines, so a repository to turn on sits under the row that waits for it.
            ...missing.flatMap((s) => [needRow(s, suggestionText(s)), ...installNotes([s], new Set<string>())]),
            ...manual.flatMap((m) => [needRow(m, ""), ...installNotes([m], shown)]),
            helperOld ? hint(RESTART_HELPER_TEXT) : null,
          ])
        : null,
      sessionsShown() ? sessionRequirements() : null,
    ].filter((b): b is HTMLElement => b !== null);
  };

  // ---- Devices ----------------------------------------------------------------------
  const codecLine = (d: HardwareDevice, r: CodecRow): HTMLElement => {
    const what = d.kind === "gpu" ? "this GPU" : d.kind === "cpu" ? "this processor" : "this device";
    let status: Array<Node | string | null>;
    switch (r.status) {
      case "works":
        status = r.detail ? ["Works", h("span", { class: "muted" }, ` ${r.detail}`)] : ["Works"];
        break;
      case "needs":
        status = [h("span", { class: "hw-needs" }, needsLine(r.install!)), h("span", { class: "small muted" }, packageLine(r.install!)), installControl(r.install!)];
        break;
      case "restart":
        status = [h("span", { class: "hw-needs" }, "Needs more software")];
        break;
      case "unsupported":
        status = [h("span", { class: "muted" }, `Not supported by ${what}`)];
        break;
      default:
        status = [h("span", { class: "muted" }, "Could not be confirmed")];
    }
    return h("div", { class: "hw-codec" }, h("strong", { class: "hw-codec-name" }, r.label), ...status.filter((x): x is Node | string => x !== null));
  };

  const deviceSection = (d: HardwareDevice): HTMLElement => {
    const gpu = data.report.gpus.find((g) => g.pciAddress === d.key);
    const mon = (): MonitorGpu | null => monitorFor(d, data.gpus);
    const load = h("span", {}, engineLoadText(d, mon()));
    const memory = h("span", {}, memoryText(mon()));
    const status = h("span", {}, deviceStatus(d, mon()).text);
    liveHooks.push(() => {
      const now = device(d.key) ?? d;
      load.textContent = engineLoadText(now, monitorFor(now, data.gpus));
      memory.textContent = memoryText(monitorFor(now, data.gpus));
      status.textContent = deviceStatus(now, monitorFor(now, data.gpus)).text;
    });

    const rows: Array<Node | null> = [valueRow("Type", deviceType(d))];
    if (d.kind === "gpu") {
      rows.push(valueRow("Driver", driverText(gpu)), valueRow("PCI address", h("span", { class: "mono" }, d.key)));
      rows.push(valueRow("Render node", gpu?.renderNode ? h("span", { class: "mono" }, gpu.renderNode.startsWith("/") ? gpu.renderNode : `/dev/dri/${gpu.renderNode}`) : "None"));
      rows.push(valueRow("Video engine load", load), valueRow("Memory", memory));
    } else if (d.kind === "v4l2") {
      rows.push(valueRow("Node", h("span", { class: "mono" }, `/dev/${d.key}`)));
    }
    rows.push(valueRow("Status", status));

    // Encodes
    const codecs = codecRows(d, data.report.video);
    const shown = new Set<string>();
    const once = (text: string | null): HTMLElement | null => {
      if (!text || shown.has(text)) return null;
      shown.add(text);
      return hint(text);
    };
    const notes: Array<HTMLElement | null> = [];
    for (const r of codecs) {
      if (r.status === "needs") notes.push(...installNotes([r.install!], shown));
      if (r.status === "restart") notes.push(once(r.hint), once(RESTART_HELPER_TEXT));
      if (r.status === "other") notes.push(once(r.hint));
    }
    const hasInstallRow = codecs.some((r) => r.status === "needs" || r.status === "restart");
    if (!hasInstallRow) notes.push(once(d.message));
    rows.push(
      codecs.length
        ? valueRow("Encodes", h("div", { class: "hw-codecs" }, ...codecs.map((r) => codecLine(d, r))))
        : valueRow("Encodes", h("span", { class: "muted" }, "No encoder confirmed on this device yet")),
      ...notes,
    );

    // Videos at once
    const input = h("input", {
      class: "input syn-number hw-slots",
      type: "text",
      inputMode: "numeric",
      placeholder: defaultSlotsLabel(d.slotsDefault),
      ariaLabel: `Videos at once on ${deviceTitle(d)}`,
      autocomplete: "off",
      spellcheck: false,
      dataset: { device: d.key },
    }) as HTMLInputElement;
    const saved = slotsFieldValue(d);
    input.value = slotsDraft && slotsDraft.key === d.key ? slotsDraft.text : saved;
    const error = h("span", { class: "hw-field-error small", role: "alert" });
    const reset = toolButton("Reset", () => {
      input.value = saved;
      slotsDraft = null;
      sync();
    });
    const apply = toolButton("Apply", () => void applySlots(), { primary: true });
    let busy = false;
    const applySlots = async (): Promise<void> => {
      const parsed = parseSlotsInput(input.value, d.slotsDefault);
      if (!parsed.ok || busy) return;
      busy = true;
      apply.classList.add("is-busy");
      sync();
      try {
        const next = parseLeases({ devices: [await ctx.api.put<unknown>(`/api/hardware/devices/${encodeURIComponent(d.key)}/slots`, { slots: parsed.slots })] }).devices[0];
        slotsDraft = null;
        if (next) data.leases.devices = data.leases.devices.map((x) => (x.key === next.key ? next : x));
        if (!disposed) draw();
      } catch (e) {
        error.textContent = apiErrorMessage(e);
      } finally {
        busy = false;
        apply.classList.remove("is-busy");
        sync();
      }
    };
    function sync(): void {
      const parsed = parseSlotsInput(input.value, d.slotsDefault);
      error.textContent = parsed.ok ? "" : parsed.error;
      const same = input.value.trim() === saved;
      reset.disabled = same || busy;
      apply.disabled = !parsed.ok || same || busy;
      slotsDraft = same ? null : { key: d.key, text: input.value };
    }
    input.addEventListener("input", sync);
    input.addEventListener("keydown", (event) => {
      if (event.key === "Enter") {
        event.preventDefault();
        if (!apply.disabled) apply.click();
      }
    });
    sync();
    rows.push(
      h(
        "div",
        { class: "syn-field" },
        h("span", { class: "syn-field-label" }, "Videos at once"),
        h("span", { class: "syn-field-control" }, input, h("span", { class: "syn-unit muted" }, `0 to ${MAX_SLOTS}`)),
        h("span", { class: "hw-buttons" }, reset, apply),
      ),
      error,
      hint(
        `How many videos apps may encode on this device at the same time. Each 1080p video at 60 fps counts as one. ${d.used} of ${d.slots} in use now.`,
      ),
    );

    // In use on this device
    const mine = leasesOn(d.key);
    if (mine.length) {
      for (const l of mine) {
        rows.push(
          valueRow("In use", [l.app.name, l.user.displayName || l.user.username, leaseLine(l), `since ${relativeTime(l.startedAt)}`.replace("since just now", "just now")].join(" · "), toolButton("End", () => void endLease(l))),
        );
      }
    } else {
      rows.push(valueRow("In use", h("span", { class: "muted" }, "Nothing")));
    }
    return panelSection(deviceTitle(d), rows);
  };

  const devicesTab = (): HTMLElement[] =>
    data.leases.devices.length
      ? [
          hint("Each section is one encoder this server has. Video engine load and Status follow the device live."),
          ...data.leases.devices.map(deviceSection),
        ]
      : [emptyList("No video encoders were found on this server.")];

  // ---- In use -----------------------------------------------------------------------
  const inUseTab = (): HTMLElement[] => [
    panelSection("In use now", [
      hint("Apps reserve an encoder while they stream video for someone. End stops that reservation; the app usually starts a new one."),
      ...(data.leases.leases.length
        ? data.leases.leases.map((l) =>
            valueRow(
              l.app.name,
              [l.user.displayName || l.user.username, leaseLine(l), labelOf(l.device), `since ${relativeTime(l.startedAt)}`.replace("since just now", "just now")].join(" · "),
              toolButton("End", () => void endLease(l)),
            ),
          )
        : [emptyList("Nothing is using an encoder right now.")]),
    ]),
    sessionsShown()
      ? panelSection("Browser sessions", [
          hint("A browser session is a real browser that RAST runs on this server for one person. End closes that browser; the app learns it ended and can start a new one."),
          ...(data.sessions.sessions.length ? data.sessions.sessions.map(sessionRow) : [emptyList("Browser sessions appear here while they run.")]),
        ])
      : null,
  ].filter((b): b is HTMLElement => b !== null);

  // ---- Apps -------------------------------------------------------------------------
  const appsTab = (): HTMLElement[] => {
    const intro = hint("An app may use only the encoders you allow here. Apps start with none. Turning one off stops what the app is encoding on it.");
    const sessionNote = data.grants.apps.some((a) => a.sessions !== null) ? hint(SESSIONS_INTRO_TEXT) : null;
    if (!data.grants.apps.length) return [intro, emptyList("Apps with a server program appear here")];
    return [
      intro,
      sessionNote,
      ...data.grants.apps.map((app) =>
        panelSection(
          app.name,
          [
            ...grantSwitches(app, data.grants.devices, data.leases.leases).map((s) => valueRow(s.label, grantSwitch(app.appId, app.name, s.key, s.label, s.allowed, s.leases))),
            ...(app.sessions === null
              ? []
              : [
                  valueRow("Browser sessions", grantSwitch(app.appId, app.name, "sessions", "browser sessions", app.sessions, sessionsOf(app.appId).length)),
                  hint(SESSIONS_SWITCH_TEXT),
                ]),
            ...(app.webApps === null
              ? []
              : [valueRow("Web apps", grantSwitch(app.appId, app.name, "webapps", "web apps", app.webApps, 0)), hint(WEB_APPS_SWITCH_TEXT)]),
            ...(app.engine === null
              ? []
              : [valueRow("Run web apps", grantSwitch(app.appId, app.name, "engine", "running web apps", app.engine, 0)), hint(ENGINE_SWITCH_TEXT)]),
          ],
          { aside: badge(app.running ? "Running" : "Stopped", app.running ? "ok" : "neutral") },
        ),
      ),
    ].filter((b): b is HTMLElement => b !== null);
  };

  // ---- Drawing ----------------------------------------------------------------------
  function draw(): void {
    liveHooks = [];
    checkedLabel.lastChild!.textContent = `Live · ${formatTime(Date.now())}`;
    const scroller = host.closest<HTMLElement>(".cp-content");
    const top = scroller?.scrollTop ?? 0;
    const focusedKey = document.activeElement instanceof HTMLInputElement && body.contains(document.activeElement) ? (document.activeElement.dataset.device ?? null) : null;
    const problem = installError
      ? banner({
          kind: "error",
          title: installError.title,
          message: installError.message,
          action: h("button", { class: "btn btn-sm", type: "button", onClick: () => ((installError = null), draw()) }, "Dismiss"),
        })
      : null;
    const parts = current === "devices" ? devicesTab() : current === "inuse" ? inUseTab() : current === "apps" ? appsTab() : generalTab();
    body.replaceChildren(...(problem ? [problem] : []), ...parts);
    if (scroller) scroller.scrollTop = top;
    if (focusedKey) body.querySelector<HTMLInputElement>(`input[data-device="${CSS.escape(focusedKey)}"]`)?.focus();
  }
  draw();

  // ---- Live -------------------------------------------------------------------------
  const realtime = getRealtime(ctx.events);
  const readAll = debounceTask(() => void reload(["report", "leases", "grants", "sessions"]), 400);
  const readSessionsSoon = debounceTask(() => void reload(["sessions", "leases"]), 250);
  const readLeasesSoon = debounceTask(() => void reload(["leases", "grants"]), 250);
  const readGrantsSoon = debounceTask(() => void reload(["grants", "leases"]), 250);
  const paintLive = (): void => {
    for (const hook of liveHooks) hook();
  };
  const watching = (id: string | undefined): id is string => Boolean(id) && (data.report.install.some((i) => i.jobId === id) || [...started.values()].includes(id!));
  const finish = (event: JobEvent | null | undefined, ok: boolean): void => {
    if (!watching(event?.id)) return;
    for (const [name, id] of started) if (id === event!.id) started.delete(name);
    if (!ok) installError = { title: "The install did not finish", message: event!.error ?? "The install stopped." };
    readAll.run();
  };
  const stops = [
    realtime.on<MonitorSnapshot>("monitor", (snapshot) => {
      data.gpus = parseGpus(snapshot?.gpus);
      paintLive();
    }),
    realtime.on("hardware.changed", () => readAll.run()),
    realtime.on("hardware.leases", () => readLeasesSoon.run()),
    realtime.on("hardware.sessions", () => readSessionsSoon.run()),
    realtime.on("hardware.grants", () => readGrantsSoon.run()),
    realtime.on("package.changed", () => readGrantsSoon.run()),
    realtime.on<JobEvent>("job.progress", (event) => {
      if (!event?.id || !event.message || !watching(event.id)) return;
      jobLines.set(event.id, event.message);
      for (const el of host.querySelectorAll<HTMLElement>(`[data-job-line="${CSS.escape(event.id)}"]`)) el.textContent = event.message;
    }),
    realtime.on<JobEvent>("job.done", (event) => finish(event, true)),
    realtime.on<JobEvent>("job.failed", (event) => finish(event, false)),
    realtime.onResync(() => readAll.run()),
  ];
  const clock = window.setInterval(paintLive, 30_000);

  return () => {
    disposed = true;
    window.clearInterval(clock);
    readAll.cancel();
    readLeasesSoon.cancel();
    readSessionsSoon.cancel();
    readGrantsSoon.cancel();
    for (const stop of stops) stop();
  };
}
