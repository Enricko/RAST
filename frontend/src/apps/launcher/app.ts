// The Applications folder as the desktop knows it; the window's code loads when it opens.

import type { AppDefinition } from "../../core/app";
import { loadPart } from "../../core/parts";

export const LAUNCHER_ID = "launcher";

export const launcherApp: AppDefinition = {
  id: LAUNCHER_ID,
  name: "Applications",
  icon: "apps",
  description: "Every app you can open",
  singleton: true,
  defaultSize: { w: 900, h: 600 },
  minSize: { w: 360, h: 320 },
  async mount(ctx) {
    const { mountLauncher } = await loadPart(() => import("./index"));
    return mountLauncher(ctx);
  },
};
