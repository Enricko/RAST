// Control Panel as the desktop knows it; the window's code loads when it opens.

import type { AppDefinition } from "../../core/app";
import { loadPart } from "../../core/parts";

export const controlPanelApp: AppDefinition = {
  id: "controlpanel",
  name: "Control Panel",
  icon: "control",
  description: "Profile, users, shared folders, storage and system settings",
  singleton: true,
  defaultSize: { w: 1060, h: 700 },
  minSize: { w: 420, h: 380 },
  async mount(ctx) {
    const { mountControlPanel } = await loadPart(() => import("./index"));
    return mountControlPanel(ctx);
  },
};
