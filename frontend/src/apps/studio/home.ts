// The first page of Web Apps: every app in a row, with how it is, where it
// opens and the one thing to do next.

import { h } from "../../core/dom";
import { relativeTime } from "../../core/format";
import { iconSvg } from "../../core/icons";
import { moreButton } from "./actions";
import { addresses, releaseState, sourceText, STATUS_LABEL, summary, type ProjectView } from "./model";
import { mark, outButton, smallButton, statusText } from "./parts";
import type { Page, Studio } from "./studio";

/** A search box is worth its place from this many apps on. */
const SEARCH_FROM = 6;

const LANGUAGES = "HTML, PHP and Laravel, Node.js, Next.js, Python, Django, Go, Rust, Ruby, Java, .NET, Bun, Deno and anything with a Dockerfile";

export function homePage(studio: Studio): Page {
  const line = h("p", { class: "st-head-text" });
  const search = h("input", { class: "input st-search", type: "search", placeholder: "Search", ariaLabel: "Search web apps", spellcheck: false });
  const domains = smallButton("Domains", () => void studio.go({ page: "domains" }), { icon: "network", title: "How domains reach this server, for every app" });
  const add = smallButton("New web app", () => void studio.go({ page: "new" }), { icon: "plus", primary: true });
  const head = h("header", { class: "st-head" }, h("div", { class: "st-head-main" }, h("h2", { class: "st-title" }, "Web Apps"), line), h("div", { class: "st-head-actions" }, search, domains, add));
  const body = h("div", { class: "st-scroll" });
  const el = h("div", { class: "st-page" }, head, body);

  function render(): void {
    const projects = studio.projects();
    search.hidden = projects.length < SEARCH_FROM;
    if (!projects.length) {
      line.textContent = "Put a website or web app online.";
      body.replaceChildren(welcome(studio));
      return;
    }
    line.textContent = summary(projects);
    const query = search.hidden ? "" : search.value.trim().toLowerCase();
    const found = projects.filter((p) => !query || [p.name, p.slug, sourceText(p), kindOf(p), ...p.domains.map((d) => d.domain)].some((text) => text.toLowerCase().includes(query)));
    const top = body.scrollTop;
    body.replaceChildren(found.length ? h("div", { class: "st-apps", role: "list" }, ...found.map((p) => row(studio, p))) : h("p", { class: "st-none" }, `No app matches "${search.value.trim()}".`));
    body.scrollTop = top;
  }
  search.addEventListener("input", render);
  render();
  return { el, update: render };
}

/** The framework or language RAST knows of an app. */
export function kindOf(p: ProjectView): string {
  return p.live?.kind || p.detected?.kind || p.latest?.kind || "";
}

function row(studio: Studio, p: ProjectView): HTMLElement {
  const [address] = addresses(p, window.location.origin);
  const building = p.status === "deploying" && p.latest ? releaseState(p.latest, false) : "";
  const when = p.latest ? `${p.latest.state === "failed" ? "Tried" : "Deployed"} ${relativeTime(p.latest.createdAt)}` : `Added ${relativeTime(p.createdAt)}`;
  const open = h(
    "button",
    { class: "st-app-open", type: "button", title: `${p.name}: overview, deployments, domains and settings` },
    mark(p.name),
    h("span", { class: "st-app-main" }, h("strong", {}, p.name), h("span", { class: "st-app-sub" }, address?.text ?? sourceText(p))),
    statusText(p.status, building || (p.staged && p.status === "running" ? "Live, one waits" : STATUS_LABEL[p.status])),
    h("span", { class: "st-app-from" }, h("span", {}, kindOf(p) || (p.gitUrl ? "Git repository" : "Folder")), h("span", { class: "st-app-sub" }, sourceText(p))),
    h("span", { class: "st-app-when" }, when),
  );
  open.addEventListener("click", () => void studio.go({ page: "app", id: p.id, tab: "overview" }));
  return h("div", { class: "st-app", role: "listitem" }, open, h("div", { class: "st-app-actions" }, nextAction(studio, p), moreButton(studio, () => studio.find(p.id))));
}

/** The one thing to do next with an app. */
function nextAction(studio: Studio, p: ProjectView): HTMLElement | null {
  const [address] = addresses(p, window.location.origin);
  switch (p.status) {
    case "running":
      return address ? outButton(address.url, "Open") : null;
    case "stopped":
    case "down":
      return smallButton("Start", (button) => studio.act(button, () => studio.change(p.id, "/start")), { icon: "play" });
    case "new":
      return smallButton("Deploy", (button) => studio.act(button, () => studio.deploy(p.id)), { icon: "upload", primary: true });
    case "failed":
      return smallButton("See why", () => void studio.go({ page: "app", id: p.id, tab: "overview" }));
    case "deploying":
      return null;
  }
}

function welcome(studio: Studio): HTMLElement {
  const step = (number: string, title: string, text: string): HTMLElement => h("li", {}, h("span", { class: "st-start-number" }, number), h("div", {}, h("strong", {}, title), h("p", {}, text)));
  const add = h("button", { class: "btn btn-primary", type: "button" }, iconSvg("plus", 15), "New web app");
  add.addEventListener("click", () => void studio.go({ page: "new" }));
  return h(
    "div",
    { class: "st-start" },
    h(
      "ol",
      {},
      step("1", "Choose the project", "A folder on this server, or a public Git repository."),
      step("2", "RAST builds and starts it", "It finds out how by itself, and runs each app in a container of its own."),
      step("3", "It is online", "At this server's address right away, and at a domain of your own when you add one."),
    ),
    add,
    h("p", { class: "st-start-note" }, `Works with ${LANGUAGES}.`),
  );
}
