// App Center as the desktop knows it; the window's code loads when it opens.

import type { AppDefinition } from "../../core/app";
import { loadPart } from "../../core/parts";

export const packagesApp: AppDefinition = {
  id: "packages",
  name: "App Center",
  icon: "package",
  description: "Install and manage apps and verified runtimes",
  adminOnly: true,
  singleton: true,
  defaultSize: { w: 1060, h: 700 },
  minSize: { w: 380, h: 340 },
  async mount(ctx) {
    const { mountPackages } = await loadPart(() => import("./index"));
    return mountPackages(ctx);
  },
};
