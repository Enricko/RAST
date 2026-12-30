// What the device in somebody's hand is called: "Infinix X6833B", "Mac (M2)",
// "Windows 11", "iPhone". A browser tells a page the model, the system and the
// graphics chip; the name a person gave their computer it keeps to itself, so
// that one is typed (the panel "On this desktop") and kept on the device.

interface AgentData {
  platform?: string;
  mobile?: boolean;
  getHighEntropyValues?(hints: string[]): Promise<{ model?: string; platform?: string; platformVersion?: string }>;
}

interface NavigatorLike {
  userAgent?: string;
  maxTouchPoints?: number;
  userAgentData?: AgentData;
}

/** What only shows after asking. */
export interface DeviceDetails {
  model?: string;
  platformVersion?: string;
  /** "Apple M2 Pro". */
  chip?: string;
}

/** Models that leave out who made them. */
const MAKERS: Array<[RegExp, string]> = [
  [/^(SM|GT|SC|SCV)-/i, "Samsung"],
  [/^RMX\d/i, "realme"],
  [/^(CPH|PC[A-Z]{2}|PEEM|PD[A-Z]{2})\w*\d/i, "OPPO"],
  [/^(V|I)\d{4}\w?$/, "vivo"],
  [/^(M\d{4}[A-Z]|2\d{6,}[A-Z]|2\d{3}[A-Z0-9]{4,})/, "Xiaomi"],
  [/^X\d{3,4}\w?$/, "Infinix"],
  [/^XT\d{4}/, "Motorola"],
  [/^(LE|IN|KB|NE|AC|BE|GM|HD)\d{4}$/, "OnePlus"],
  [/^ASUS_/i, "ASUS"],
  [/^TA-\d{4}/, "Nokia"],
];

/** The model a phone tells, with its maker once. */
export function modelName(model: string): string | null {
  const plain = model.replace(/^ASUS_/i, "ASUS ").replace(/_/g, " ").replace(/\s+/g, " ").trim();
  // Browsers that keep the model to themselves say "K".
  if (!plain || plain === "K" || /^(mobile|tablet|unknown|wv)$/i.test(plain)) return null;
  const maker = MAKERS.find(([shape]) => shape.test(model))?.[1];
  return (maker && !plain.toLowerCase().startsWith(maker.toLowerCase()) ? `${maker} ${plain}` : plain).slice(0, 40);
}

/** What a person calls the device in their hand. */
export function deviceName(nav: NavigatorLike = navigator, details: DeviceDetails = known): string {
  const agent = nav.userAgent ?? "";
  if (/iPhone/.test(agent)) return "iPhone";
  // An iPad says it is a Mac; a Mac has no touch screen.
  if (/iPad/.test(agent) || (/Macintosh/.test(agent) && (nav.maxTouchPoints ?? 0) > 1)) return "iPad";
  if (/Android/.test(agent)) {
    const told = details.model || (/Android [\d.]+; (?:[a-z]{2}[-_][a-zA-Z]{2}; )?([^;)]+?)(?: Build\/|\))/.exec(agent)?.[1] ?? "");
    return modelName(told) ?? (/Mobile/.test(agent) ? "Android phone" : "Android tablet");
  }
  if (/Windows/.test(agent)) {
    // Windows 11 still says "Windows NT 10.0"; its platform version tells.
    const major = Number.parseInt(details.platformVersion ?? "", 10);
    return major >= 13 ? "Windows 11" : major >= 1 ? "Windows 10" : "Windows";
  }
  if (/CrOS/.test(agent)) return "Chromebook";
  if (/Mac/.test(agent)) {
    const chip = /Apple (M\d+(?: (?:Pro|Max|Ultra))?)/.exec(details.chip ?? "")?.[1];
    return chip ? `Mac (${chip})` : "Mac";
  }
  if (/Linux/.test(agent)) return "Linux";
  return "Other device";
}

/** A phone or tablet, by what it is called. */
export function isHandheld(device: string): boolean {
  return !/^(Windows|Mac|Linux|Chromebook|Other device)/.test(device);
}

let known: DeviceDetails = {};

function graphicsChip(): string | undefined {
  try {
    const gl = document.createElement("canvas").getContext("webgl");
    const info = gl?.getExtension("WEBGL_debug_renderer_info");
    const chip = gl && info ? String(gl.getParameter(info.UNMASKED_RENDERER_WEBGL)) : undefined;
    gl?.getExtension("WEBGL_lose_context")?.loseContext();
    return chip;
  } catch {
    return undefined;
  }
}

/** Ask the browser what this device is, for half a second at most. */
export async function learnDevice(nav: NavigatorLike = navigator): Promise<void> {
  const late = new Promise<undefined>((done) => setTimeout(done, 500));
  const asked = nav.userAgentData?.getHighEntropyValues?.(["model", "platformVersion"]).catch(() => undefined);
  const told = await Promise.race([asked, late]);
  const mac = /Macintosh/.test(nav.userAgent ?? "") && !nav.maxTouchPoints;
  const chip = mac ? graphicsChip() : undefined;
  known = {
    ...(told?.model ? { model: told.model } : {}),
    ...(told?.platformVersion ? { platformVersion: told.platformVersion } : {}),
    ...(chip ? { chip } : {}),
  };
}
