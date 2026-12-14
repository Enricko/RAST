// What an app prints, as it prints it.

import { h } from "../../core/dom";
import { errorMessage } from "../../core/ui";
import { liveLabel } from "../controlpanel/panel";
import { emptyPage, logView, poll, smallButton, copyLog } from "./parts";
import type { Studio, TabPage } from "./studio";

const LOG_EVERY = 2000;

export function logsTab(studio: Studio, id: string): TabPage {
  const search = h("input", { class: "input st-search", type: "search", placeholder: "Only lines with…", ariaLabel: "Show only lines with this text", spellcheck: false });
  const toEnd = smallButton("Go to the end", () => log.toEnd(), { icon: "arrowDown", ghost: true });
  toEnd.hidden = true;
  const log = logView("What the app prints", { onFollow: (following) => (toEnd.hidden = following) });
  const page = h("div", { class: "st-logs" }, h("div", { class: "syn-toolbar" }, search, liveLabel(), h("span", { class: "syn-toolbar-end" }), toEnd, copyLog(log)), log.el);
  const el = h("div", { class: "st-scroll is-filled" });
  search.addEventListener("input", () => log.filter(search.value));
  let read = false;

  function render(): void {
    const p = studio.find(id);
    if (!p) return;
    if (p.live?.mode === "server") {
      if (!page.isConnected) el.replaceChildren(page);
      return;
    }
    el.replaceChildren(
      p.live
        ? emptyPage({ icon: "logs", title: "These are pages", text: "RAST serves this app's pages itself. Apps with a server of their own show what it prints here." })
        : emptyPage({ icon: "logs", title: "Nothing to show yet", text: "What the app prints shows here once it is deployed. The build's output is under Deployments." }),
    );
  }

  async function load(): Promise<void> {
    if (studio.find(id)?.live?.mode !== "server") return;
    try {
      const res = await studio.ctx.api.get<{ lines: string[] }>(studio.path(id, "/logs"));
      log.set(res.lines.join("\n") || "The app has printed nothing so far.");
      read = true;
    } catch (error) {
      if (!read) log.set(errorMessage(error));
    }
  }

  const stop = poll(studio.ctx, LOG_EVERY, load);
  render();
  void load();
  return {
    el,
    update() {
      render();
      void load();
    },
    dispose: stop,
  };
}
