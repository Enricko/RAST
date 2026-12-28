// A live window as the desktop knows it; the window's code loads when it opens.

import type { AppContext, AppDefinition } from "../../core/app";
import { fromPart } from "../../core/parts";

export const liveApp: AppDefinition = {
  id: "live",
  name: "Live window",
  icon: "eye",
  description: "An app's window on the server, as it happens",
  defaultSize: { w: 1040, h: 720 },
  minSize: { w: 420, h: 320 },
  mount: fromPart(() => import("./index"), (part, ctx: AppContext) => part.mountLive(ctx)),
};
