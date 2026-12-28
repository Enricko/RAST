// File Station as the desktop knows it; the window's code loads when it opens.

import type { AppContext, AppDefinition } from "../../core/app";
import { fromPart } from "../../core/parts";
import { FILES_WIDGETS } from "./widgets";

export const filesApp: AppDefinition = {
  id: "files",
  name: "File Station",
  icon: "files",
  description: "Browse, upload, download and organise your files",
  singleton: true,
  extraWindows: true,
  defaultSize: { w: 1080, h: 680 },
  minSize: { w: 380, h: 300 },
  widgets: FILES_WIDGETS,
  mount: fromPart(() => import("./station"), (part, ctx: AppContext) => part.mountFileStation(ctx)),
};
