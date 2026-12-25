// Control Panel → Share links (administrators). Links: every public link on
// this server with its owner, how long it works and whether it does now; copy
// or stop it. Rules: who may share, from where, for how long, and whether a
// link needs a password. Follows `links.changed` live.

import { apiErrorMessage } from "../../core/api";
import { badge, pager } from "../../core/components";
import { debounce, h } from "../../core/dom";
import { formatDateTime } from "../../core/format";
import { iconSvg } from "../../core/icons";
import { debounceTask, getRealtime } from "../../core/realtime";
import { confirmDialog } from "../../core/ui";
import { copyLink } from "../files/share-dialogs";
import { linkFacts, linkProblem, type ShareLink, type ShareLinkList } from "../files/share-links";
import { sectionErrorState, type TabRenderContext } from "./common";
import { daysOf, hoursOf, type LinkRules, type RulesView } from "./link-rules";
import { applyBar, checkOption, emptyList, expandRow, hint, numberField, panelSection, radioGroup, tabStrip, toolButton, toolbar, valueRow } from "./panel";

const TABS = [
  { id: "links", label: "Links" },
  { id: "rules", label: "Rules" },
];
const PER_PAGE = 50;

export async function renderLinksTab(tab: TabRenderContext): Promise<() => void> {
  const { ctx, host } = tab;
  const content = h("div", { class: "syn-body" });
  let stop: () => void = () => undefined;
  let token = 0;

  const show = async (id: string): Promise<void> => {
    const mine = ++token;
    strip.set(id);
    stop();
    stop = () => undefined;
    const place = h("div", {});
    const cleanup = await (id === "rules" ? renderRules(tab, place) : renderLinks(tab, place, strip.count));
    if (mine !== token) {
      cleanup();
      return;
    }
    stop = cleanup;
    content.replaceChildren(place);
  };
  const strip = tabStrip(TABS, "links", (id) => {
    ctx.saveState({ tab: "links", section: id });
    void show(id);
  });
  await show(tab.section === "rules" ? "rules" : "links");
  host.replaceChildren(h("div", { class: "syn-page" }, strip.el, content));
  return () => {
    token += 1;
    stop();
  };
}

// ------------------------------------------------------------------- links

async function renderLinks(
  { ctx }: TabRenderContext,
  place: HTMLElement,
  count: (id: string, value: number) => void,
): Promise<() => void> {
  let query = "";
  let page = 1;
  let asked = 0;
  let disposed = false;
  /** The rows somebody opened stay open when the list is drawn again. */
  const open = new Set<string>();

  const list = h("div", { class: "syn-list", role: "list", ariaLabel: "Share links" });
  const pages = pager((next) => {
    page = next;
    void load();
  });
  const foot = h("div", { class: "cp-table-foot", hidden: true }, pages.el);
  const search = h("input", {
    class: "input users-search",
    type: "search",
    placeholder: "Search by file or owner…",
    ariaLabel: "Search share links",
  });
  search.addEventListener(
    "input",
    debounce(() => {
      query = search.value.trim();
      page = 1;
      void load();
    }, 280),
  );

  const stopLink = async (link: ShareLink): Promise<void> => {
    const ok = await confirmDialog({
      within: ctx.root,
      title: "Stop this link?",
      message: `The link of ${link.owner} to “${link.path}” stops working for everyone who has it. The ${link.kind === "dir" ? "folder" : "file"} itself stays.`,
      confirmLabel: "Stop link",
      danger: true,
    });
    if (!ok) return;
    try {
      await ctx.api.del(`/api/links/${encodeURIComponent(link.id)}`);
      ctx.toast.success("Link stopped");
      await load();
    } catch (error) {
      ctx.toast.error(`Could not stop the link: ${apiErrorMessage(error)}`);
    }
  };

  const row = (link: ShareLink): HTMLElement => {
    const mine = link.ownerId === ctx.store.get().user?.id;
    const problem = linkProblem(link, mine);
    return expandRow({
      icon: iconSvg(link.kind === "dir" ? "folder" : "file", 18),
      title: [link.path],
      subtitle: [
        [link.owner, ...linkFacts(link)].join(" · "),
        ...(problem ? [" ", badge(link.state === "missing" ? "Item gone" : "Paused", "warn")] : []),
      ],
      open: open.has(link.id),
      onToggle: (now) => {
        if (now) open.add(link.id);
        else open.delete(link.id);
      },
      detail: () =>
        h(
          "div",
          {},
          problem ? hint(problem) : null,
          valueRow("Owner", link.owner),
          valueRow("Works until", formatDateTime(link.expiresAt)),
          valueRow("Made", formatDateTime(link.createdAt)),
          valueRow("Password", link.hasPassword ? "Needed to open it" : "None"),
          toolbar(
            toolButton("Copy link", () => void copyLink(ctx, link), { icon: "copy" }),
            toolButton("Stop link", () => void stopLink(link), { icon: "close" }),
          ),
        ),
    });
  };

  async function load(quiet = false): Promise<void> {
    const mine = ++asked;
    try {
      const found = await ctx.api.get<ShareLinkList>("/api/links", {
        all: true,
        check: true,
        q: query || undefined,
        page,
        perPage: PER_PAGE,
      });
      if (disposed || mine !== asked) return;
      const last = Math.max(1, Math.ceil(found.total / PER_PAGE));
      if (page > last) {
        page = last;
        void load(quiet);
        return;
      }
      if (!query) count("links", found.total);
      list.replaceChildren(
        ...(found.items.length > 0
          ? found.items.map(row)
          : [
              emptyList(
                query
                  ? `No link matches “${query}”.`
                  : "Nobody shares anything with a link right now. People make them in File Station: right-click an item and choose Share link.",
              ),
            ]),
      );
      pages.update({ page, totalPages: last, totalItems: found.total });
      foot.hidden = last <= 1;
    } catch (error) {
      if (quiet || disposed || mine !== asked) return;
      list.replaceChildren(sectionErrorState(apiErrorMessage(error), () => void load()));
    }
  }

  await load();
  place.append(
    hint("Anyone who has one of these links can open its file or folder without an account, until it expires or somebody stops it."),
    toolbar(search),
    list,
    foot,
  );

  const realtime = getRealtime(ctx.events);
  const refresh = debounceTask(() => void load(true), 300);
  const stops = [
    // What a link can do follows its owner's account and rights too.
    ...["links.changed", "access.changed", "user.changed", "group.changed"].map((kind) => realtime.on(kind, () => refresh.run())),
    realtime.onResync(() => refresh.run()),
  ];
  return () => {
    disposed = true;
    refresh.cancel();
    for (const end of stops) end();
  };
}

// ------------------------------------------------------------------- rules

async function renderRules({ ctx }: TabRenderContext, place: HTMLElement): Promise<() => void> {
  let view = await ctx.api.get<RulesView>("/api/links/rules");
  let disposed = false;

  const who = radioGroup({
    name: "share-link-who",
    value: view.rules.who,
    choices: [
      { value: "everyone", label: "Everyone who has File Station" },
      { value: "admins", label: "Administrators only", hint: "Links other people made pause until you allow them again." },
      { value: "nobody", label: "Nobody", hint: "Every link on this server pauses, yours too." },
    ],
    onChange: () => sync(),
  });
  const writable = checkOption({
    label: "From shared folders, only people who can change the files may share them",
    hint: "Everyone else keeps reading them in File Station. Links they already made there pause.",
    onChange: () => sync(),
  });
  const password = checkOption({
    label: "Every new link needs a password",
    hint: "Links made before stay as they are.",
    onChange: () => sync(),
  });
  const most = daysOf(view.longestHours);
  const longest = numberField({
    label: "A new link works for at most",
    value: daysOf(view.rules.maxHours),
    min: 1,
    max: most,
    unit: `days (1 to ${most})`,
    onInput: () => sync(),
  });

  const read = (): LinkRules => ({
    who: who.value() as LinkRules["who"],
    onlyWritable: writable.input.checked,
    passwordRequired: password.input.checked,
    maxHours: hoursOf(longest.value(), view.rules.maxHours),
  });
  const dirty = (): boolean => {
    const now = read();
    return (Object.keys(now) as Array<keyof LinkRules>).some((key) => now[key] !== view.rules[key]);
  };
  const fill = (): void => {
    who.set(view.rules.who);
    writable.input.checked = view.rules.onlyWritable;
    password.input.checked = view.rules.passwordRequired;
    longest.input.value = String(daysOf(view.rules.maxHours));
    sync();
  };
  const bar = applyBar({
    onApply: async () => {
      const days = longest.value();
      if (!Number.isFinite(days) || days < 1 || days > most) {
        ctx.toast.warning(`Choose between 1 and ${most} days.`);
        longest.input.focus();
        return;
      }
      try {
        view = await ctx.api.put<RulesView>("/api/links/rules", read());
        fill();
        ctx.toast.success("Rules saved");
      } catch (error) {
        ctx.toast.error(apiErrorMessage(error));
      }
    },
    onReset: () => fill(),
  });
  function sync(): void {
    const off = who.value() === "nobody";
    for (const option of [writable, password]) {
      option.input.disabled = off;
      option.el.classList.toggle("is-disabled", off);
    }
    longest.setDisabled(off);
    bar.setDirty(dirty());
  }
  fill();
  place.append(
    panelSection("Who may share with a link", [who.el]),
    panelSection("What a link may do", [writable.el, password.el, longest.el]),
    bar.el,
  );

  const realtime = getRealtime(ctx.events);
  const refresh = debounceTask(async () => {
    try {
      const fresh = await ctx.api.get<RulesView>("/api/links/rules");
      // Somebody else saved: show it, unless this page has changes of its own.
      if (disposed || dirty()) return;
      view = fresh;
      fill();
    } catch {
      // What is shown stays.
    }
  }, 300);
  const stops = [
    realtime.on<{ reason?: string }>("links.changed", (data) => {
      if (data?.reason === "rules") refresh.run();
    }),
    realtime.onResync(() => refresh.run()),
  ];
  return () => {
    disposed = true;
    refresh.cancel();
    for (const end of stops) end();
  };
}
