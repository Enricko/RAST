// Mail as the desktop knows it; the window's code loads when it opens.

import type { AppDefinition } from "../../core/app";
import { loadPart } from "../../core/parts";
import { MAIL_WIDGETS } from "./widgets";

export const mailApp: AppDefinition = {
  id: "mail",
  name: "Mail",
  icon: "mail",
  description: "Email on the server's domain",
  singleton: true,
  defaultSize: { w: 1120, h: 720 },
  minSize: { w: 560, h: 420 },
  widgets: MAIL_WIDGETS,
  async mount(ctx) {
    const { openMail } = await loadPart(() => import("./index"));
    return openMail(ctx);
  },
};
