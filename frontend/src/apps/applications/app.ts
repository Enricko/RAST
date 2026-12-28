// Docker as the desktop knows it; the window's code loads when it opens.

import type { AppDefinition } from "../../core/app";
import { loadPart } from "../../core/parts";
import { APPLICATIONS_WIDGETS } from "./widgets";

export const applicationsApp: AppDefinition = {
  id: "applications",
  name: "Docker",
  icon: "docker",
  description: "Deploy and manage Docker containers",
  adminOnly: true,
  singleton: true,
  defaultSize: { w: 1040, h: 680 },
  minSize: { w: 380, h: 320 },
  widgets: APPLICATIONS_WIDGETS,
  async mount(ctx) {
    const { mountApplications } = await loadPart(() => import("./index"));
    return mountApplications(ctx);
  },
};
