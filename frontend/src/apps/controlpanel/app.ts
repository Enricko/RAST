// Control Panel as the desktop knows it; the window's code loads when it opens.

import type { AppContext, AppDefinition } from "../../core/app";
import { fromPart } from "../../core/parts";

export const controlPanelApp: AppDefinition = {
  id: "controlpanel",
  name: "Control Panel",
  icon: "control",
  description: "Profile, users, shared folders, storage and system settings",
  singleton: true,
  defaultSize: { w: 1060, h: 700 },
  minSize: { w: 420, h: 380 },
  mount: fromPart(() => import("./index"), (part, ctx: AppContext) => part.mountControlPanel(ctx)),
};
