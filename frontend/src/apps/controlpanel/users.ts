// Control Panel → Users: paginated account administration with role, status,
// quota, password reset and session management.

import { sharedDialog } from "../../core/shared-dialog";
import { ApiError, apiErrorMessage } from "../../core/api";
import { badge, pager, switchControl } from "../../core/components";
import { debounce, h } from "../../core/dom";
import {
  formField,
  gibText,
  gibToBytes,
  parseGib,
  passwordField,
  validateGib,
  validatePassword,
  validateRequiredText,
  validateUsername,
} from "../../core/forms";
import { formatDateTime, relativeTime } from "../../core/format";
import { appIconSvg, iconSvg } from "../../core/icons";
import { debounceTask, getRealtime } from "../../core/realtime";
import type {
  AccessRules,
  EffectiveAccess,
  GroupRef,
  Page,
  SessionInfo,
  Share,
  SystemInfo,
  User,
  UserSessionList,
} from "../../core/types";
import { confirmDialog, contextMenu, errorMessage, modal } from "../../core/ui";
import {
  activeBadge,
  createSaveWorkflow,
  describeUserAgent,
  lastLoginCell,
  quotaCell,
  roleBadge,
  type SaveWorkflow,
  type TabRenderContext,
} from "./common";
import {
  accessAvailability,
  createEffectiveAccessPanel,
  createEntityPicker,
  groupChips,
  loadUserAccessData,
  renderDirectRulesEditor,
  type EffectiveAccessPanel,
  type EntityPicker,
  type PickerOption,
  type ShareRef,
} from "./access-ui";
import { renderGroupsView } from "./groups";
import { dialogPages, emptyList, hint, panelSection, tabStrip } from "./panel";
import { loadAppPolicies, ruleRow } from "./rules-editor";

const PER_PAGE_OPTIONS = [10, 25, 50, 100];
const DEFAULT_PER_PAGE = 25;

function asArray<T>(value: unknown): T[] {
  return Array.isArray(value) ? (value as T[]) : [];
}

/**
 * Control Panel → Users & Groups: inner Users / Groups tabs sharing the same
 * content area and header action slot.
 */
async function renderUserGroupsSummaryTab(tab: TabRenderContext): Promise<() => void> {
  const { ctx, host, actions } = tab;
  host.replaceChildren();
  actions.replaceChildren();

  let disposed = false;
  let loadToken = 0;

  const content = h("div", { class: "syn-body" });
  host.append(h("div", { class: "syn-page" }, content));

  /** `quiet`: a live refresh keeps what is shown until there is something new. */
  async function load(quiet = false): Promise<void> {
    const token = ++loadToken;
    if (!quiet) {
      content.replaceChildren(
        h("div", { class: "loading-block" }, h("span", { class: "spinner" }), h("span", { class: "muted" }, "Loading your groups…")),
      );
    }
    try {
      const access = await ctx.api.get<EffectiveAccess>("/api/access/me", { page: 1, perPage: 25 });
      if (disposed || token !== loadToken) return;
      const groups = access.groups ?? [];
      const apps = (access.apps ?? []).filter((app) => app.fallback !== "not-installed");

      const groupBody: Array<Node> = [
        hint("Groups give their members access to shared folders and apps. These are the groups you belong to; an administrator manages them."),
        groups.length > 0
          ? h(
              "div",
              { class: "chip-row" },
              ...groups.map((group) => h("span", { class: "chip" }, iconSvg("users", 13), group.name)),
            )
          : emptyList("Your account is not a member of any group."),
      ];

      const appBody: Array<Node> = [
        hint("Which apps you may open, and whether you can change things in them or only look."),
        ...(apps.length > 0
          ? [
              h(
                "ul",
                { class: "rule-list is-flush" },
                ...apps.map((app) =>
                  ruleRow({
                    icon: appIconSvg(app.appId, app.appId === "server-files" ? "disk" : "box", 22),
                    name: app.label || app.appId,
                    control: app.allowed ? (app.readOnly ? badge("View only", "info") : badge("Allowed", "ok")) : badge("No Access", "neutral"),
                  }),
                ),
              ),
            ]
          : [emptyList("No application rules reported.")]),
      ];

      content.replaceChildren(
        panelSection("Group memberships", groupBody, {
          aside: h("span", { class: "small muted" }, groups.length === 0 ? "No groups" : `${groups.length} group${groups.length === 1 ? "" : "s"}`),
        }),
        panelSection("Apps", appBody),
      );
    } catch (error) {
      if (quiet || disposed || token !== loadToken) return;
      content.replaceChildren(
        h(
          "div",
          { class: "error-state" },
          h("div", { class: "error-title" }, "Could not load your groups"),
          h("div", { class: "error-detail" }, apiErrorMessage(error)),
          h("button", { class: "btn btn-sm", type: "button", onClick: () => void load() }, "Retry"),
        ),
      );
    }
  }

  await load();
  const realtime = getRealtime(ctx.events);
  const reload = debounceTask(() => void load(true), 300);
  const stops = [
    realtime.on("access.changed", () => reload.run()),
    realtime.on("group.changed", () => reload.run()),
    realtime.onResync(() => reload.run()),
  ];
  return () => {
    disposed = true;
    reload.cancel();
    for (const stop of stops) stop();
  };
}

export async function renderUsersTab(tab: TabRenderContext): Promise<() => void> {
  if (!tab.ctx.store.isAdmin()) {
    return renderUserGroupsSummaryTab(tab);
  }
  const { ctx, host, actions } = tab;
  host.replaceChildren();
  actions.replaceChildren();
  const requested = (ctx.params ?? {}) as { tab?: string; inner?: string; section?: string };
  let active: "users" | "groups" = requested.inner === "groups" || tab.section === "groups" ? "groups" : "users";
  let cleanup: (() => void) | void;
  let switched = false;
  let shown = 0;

  const content = h("div", { class: "users-groups-content" });
  const strip = tabStrip(
    [
      { id: "users", label: "Users" },
      { id: "groups", label: "Groups" },
    ],
    active,
    (id) => {
      active = id as "users" | "groups";
      strip.set(id);
      ctx.saveState({ tab: "users", section: id });
      void switchView();
    },
  );
  host.append(h("div", { class: "syn-page" }, strip.el, content));

  async function switchView(): Promise<void> {
    if (cleanup) {
      cleanup();
      cleanup = undefined;
    }
    // Each view in a place of its own, as in index.ts: switching quickly
    // must not leave one view's parts in the other.
    const turn = ++shown;
    const view = h("div", { class: "cp-page" });
    const viewActions = h("div", { class: "cp-page" });
    content.replaceChildren(view);
    actions.replaceChildren(viewActions);
    const innerTab: TabRenderContext = {
      ...tab,
      host: view,
      actions: viewActions,
      section: switched ? undefined : tab.section,
    };
    switched = true;
    try {
      const stop = active === "users" ? await renderUsersView(innerTab) : await renderGroupsView(innerTab);
      if (turn === shown) cleanup = stop;
      else stop();
    } catch (error) {
      view.replaceChildren(
        h(
          "div",
          { class: "error-state" },
          h("div", { class: "error-title" }, active === "users" ? "Could not load users" : "Could not load groups"),
          h("div", { class: "error-detail" }, errorMessage(error)),
          h("button", { class: "btn btn-sm", type: "button", onClick: () => void switchView() }, "Retry"),
        ),
      );
    }
  }

  await switchView();
  return () => {
    shown += 1;
    cleanup?.();
    cleanup = undefined;
  };
}

async function renderUsersView(tab: TabRenderContext): Promise<() => void> {
  const { ctx, host, actions } = tab;
  const viewer = ctx.store.get().user;
  if (!viewer) throw new Error("not authenticated");
  const viewerId = viewer.id;
  let page = 1;
  let perPage = DEFAULT_PER_PAGE;
  let query = "";
  let adminCount: number | null = null;
  let loadToken = 0;
  /** Whether the table shows accounts, not a failure or nothing yet. */
  let loaded = false;
  interface UserAccessEditorHandle {
    userId: number;
    isDirty(): boolean;
    busy(): boolean;
    notifyExternalChange(message?: string): void;
    refreshAccess(): Promise<void>;
    reload(): Promise<void>;
  }
  let openAccessEditor: UserAccessEditorHandle | null = null;

  host.replaceChildren();
  actions.replaceChildren();

  const intro = hint(
    "The people who can sign in to this server. Create accounts, set roles and storage limits, reset passwords and sign people out. Disabling an account keeps its files.",
  );

  const singleAdminBanner = h("div", { class: "banner banner-warn", hidden: true, role: "status" });
  singleAdminBanner.append(
    h("span", { class: "banner-icon" }, iconSvg("shieldAlert", 17)),
    h(
      "div",
      { class: "banner-body" },
      h("div", { class: "banner-title" }, "Only one administrator"),
      h("div", { class: "banner-message" }, "RAST will not allow the last active administrator to be demoted or disabled."),
    ),
  );

  const search = h("input", {
    class: "input users-search",
    type: "search",
    placeholder: "Search users…",
    ariaLabel: "Search users",
  });
  const countLabel = h("div", { class: "small muted" });
  const perPageSelect = h(
    "select",
    { class: "select select-sm", ariaLabel: "Rows per page" },
    ...PER_PAGE_OPTIONS.map((value) => h("option", { value: String(value), selected: value === perPage }, `${value} / page`)),
  );
  perPageSelect.addEventListener("change", () => {
    perPage = Number(perPageSelect.value) || DEFAULT_PER_PAGE;
    page = 1;
    void load();
  });

  const toolbar = h(
    "div",
    { class: "cp-toolbar" },
    h("div", { class: "search-wrap" }, h("span", { class: "search-icon" }, iconSvg("search", 16)), search),
    h("div", { class: "cp-toolbar-spacer" }),
    countLabel,
    perPageSelect,
  );

  const tableBody = h("tbody");
  const table = h(
    "table",
    { class: "table users-table" },
    h(
      "thead",
      {},
      h(
        "tr",
        {},
        h("th", {}, "User"),
        h("th", { class: "users-role" }, "Role"),
        h("th", { class: "users-groups" }, "Groups"),
        h("th", { class: "users-status" }, "Status"),
        h("th", { class: "quota-col" }, "Quota"),
        h("th", { class: "users-seen" }, "Last sign-in"),
        h("th", { class: "actions-col" }, h("span", { class: "sr-only" }, "Actions")),
      ),
    ),
    tableBody,
  );
  const pagerControl = pager((nextPage) => {
    page = nextPage;
    void load();
  });
  const footer = h("div", { class: "cp-table-foot" }, pagerControl.el);

  const addButton = h(
    "button",
    { class: "btn btn-primary", type: "button", onClick: () => openCreateModal() },
    iconSvg("plus", 16),
    "Add user",
  );
  actions.appendChild(addButton);

  host.append(intro, singleAdminBanner, toolbar, h("div", { class: "table-wrap cp-table-wrap" }, table), footer);

  const debouncedSearch = debounce(() => {
    query = search.value.trim();
    page = 1;
    void load();
  }, 280);
  search.addEventListener("input", debouncedSearch);

  // ------------------------------------------------------------------ data
  async function refreshAdminCount(): Promise<void> {
    try {
      const info = await ctx.api.get<SystemInfo>("/api/system/info");
      adminCount = info.counts.admins;
      singleAdminBanner.hidden = adminCount > 1;
    } catch {
      adminCount = null;
      singleAdminBanner.hidden = true;
    }
  }

  /** `quiet`: a live refresh keeps the rows shown until there are new ones. */
  async function load(quiet = false): Promise<void> {
    const token = ++loadToken;
    quiet &&= loaded;
    if (!quiet) renderLoading();
    try {
      const response = await ctx.api.get<Page<User>>("/api/users", {
        page,
        perPage,
        q: query || undefined,
      });
      if (token !== loadToken) return;
      const pageCount = Math.max(1, Math.ceil(response.total / perPage));
      if (page > pageCount && response.total > 0) {
        page = pageCount;
        void load(quiet);
        return;
      }
      loaded = true;
      renderRows(response.items);
      const start = response.total === 0 ? 0 : (response.page - 1) * response.perPage + 1;
      const end = Math.min(response.total, response.page * response.perPage);
      countLabel.textContent = response.total === 0 ? "No accounts" : `${start}–${end} of ${response.total}`;
      pagerControl.update({ page: response.page, totalPages: pageCount, totalItems: response.total });
      // One page needs no way to the next.
      footer.hidden = pageCount <= 1;
    } catch (error) {
      if (quiet || token !== loadToken) return;
      loaded = false;
      tableBody.replaceChildren(
        h(
          "tr",
          {},
          h(
            "td",
            { colspan: 7 },
            h(
              "div",
              { class: "error-state inline-state" },
              h("div", { class: "error-title" }, "Could not load users"),
              h("div", { class: "error-detail" }, apiErrorMessage(error)),
              h("button", { class: "btn btn-sm", type: "button", onClick: () => void load() }, "Retry"),
            ),
          ),
        ),
      );
      countLabel.textContent = "";
    }
  }

  function renderLoading(): void {
    tableBody.replaceChildren(
      ...Array.from({ length: 5 }, () =>
        h(
          "tr",
          { class: "is-loading" },
          ...Array.from({ length: 6 }, () => h("td", {}, h("div", { class: "skeleton-line", ariaHidden: true }))),
        ),
      ),
    );
  }

  function renderRows(users: User[]): void {
    tableBody.replaceChildren();
    if (users.length === 0) {
      tableBody.appendChild(
        h(
          "tr",
          {},
          h(
            "td",
            { colspan: 7 },
            h(
              "div",
              { class: "table-empty" },
              query ? `No accounts match “${query}”.` : "No user accounts exist yet.",
            ),
          ),
        ),
      );
      return;
    }
    for (const user of users) {
      const isSelf = user.id === viewerId;
      const actionButton = h(
        "button",
        {
          class: "btn btn-icon btn-subtle btn-sm",
          type: "button",
          ariaLabel: `Actions for ${user.username}`,
          title: "Account actions",
        },
        iconSvg("more", 16),
      );
      actionButton.addEventListener("click", () => {
        const rect = actionButton.getBoundingClientRect();
        const canDeactivate = !isSelf && !(user.role === "admin" && user.active && adminCount === 1);
        contextMenu(
          rect.right - 12,
          rect.bottom + 4,
          [
            { label: "Edit user", icon: "edit", onClick: () => openEditModal(user) },
            { label: "Reset password", icon: "key", onClick: () => openReset(user) },
            ...(user.twoFactorEnabled
              ? [{ label: "Reset 2FA", icon: "shield", danger: true, onClick: () => openTwoFactor(user) }]
              : []),
            { label: "View sessions", icon: "sessions", onClick: () => openSessionsModal(user) },
            "separator",
            user.active
              ? {
                  label: "Disable account",
                  icon: "power",
                  danger: true,
                  disabled: !canDeactivate,
                  onClick: () => void deactivateUser(user),
                }
              : { label: "Enable account", icon: "check", onClick: () => void enableUser(user) },
          ],
          { ariaLabel: `${user.username} actions` },
        );
      });
      const row = h(
        "tr",
        {},
        h(
          "td",
          {},
          h(
            "div",
            { class: "user-cell" },
            h("span", { class: "avatar avatar-sm" }, (user.displayName || user.username).slice(0, 1).toUpperCase()),
            h(
              "span",
              { class: "user-cell-text" },
              h("span", { class: "user-cell-name" }, user.displayName || user.username, isSelf ? h("span", { class: "badge badge-you" }, "you") : null, user.twoFactorEnabled ? badge("2FA", "ok") : null),
              h("span", { class: "user-cell-id small faint" }, `@${user.username}`),
              // Narrow windows: the Role and Status columns, folded in here.
              h("span", { class: "user-cell-badges" }, roleBadge(user.role), activeBadge(user.active)),
            ),
          ),
        ),
        h("td", { class: "users-role" }, roleBadge(user.role)),
        h("td", { class: "users-groups" }, groupChips(user.groups, 2)),
        h(
          "td",
          { class: "users-status" },
          activeBadge(user.active),
          h(
            "div",
            { class: "users-seen-inline small faint", title: user.lastLoginAt ? `Last sign-in ${formatDateTime(user.lastLoginAt)}` : "" },
            user.lastLoginAt ? relativeTime(user.lastLoginAt) : "Never signed in",
          ),
        ),
        h("td", { class: "quota-col" }, quotaCell(user)),
        h("td", { class: "users-seen" }, lastLoginCell(user)),
        h("td", { class: "actions-col" }, actionButton),
      );
      row.addEventListener("dblclick", () => openEditModal(user));
      tableBody.appendChild(row);
    }
  }

  // ---------------------------------------------------------------- actions
  async function fetchGroupsPage(query: string, pageNumber: number, perPage: number): Promise<{ items: PickerOption[]; total: number }> {
    const response = await ctx.api.get<Page<GroupRef>>("/api/groups", {
      q: query || undefined,
      page: pageNumber,
      perPage,
    });
    return {
      items: asArray<GroupRef>(response.items).map((group) => ({ id: Number(group.id), label: group.name })),
      total: Number(response.total ?? 0),
    };
  }

  function plural(count: number, one: string, many = `${one}s`): string {
    return `${count} ${count === 1 ? one : many}`;
  }

  function openCreateModal(): void {
    void openCreateModalAsync();
  }

  let creating = false;
  async function openCreateModalAsync(): Promise<void> {
    if (creating) return;
    creating = true;
    // Shared folders and apps feed the direct-rule editor; groups load inside the picker.
    const problems: string[] = [];
    const [sharesLoad, appsLoad] = await Promise.allSettled([ctx.api.get<Share[]>("/api/shares"), loadAppPolicies(ctx)]);
    const shares: ShareRef[] =
      sharesLoad.status === "fulfilled"
        ? asArray<Share>(sharesLoad.value).map((share) => ({ shareName: share.name, shareId: share.id }))
        : [];
    if (sharesLoad.status === "rejected") problems.push(`Shared folders: ${apiErrorMessage(sharesLoad.reason)}`);
    const apps = appsLoad.status === "fulfilled" ? appsLoad.value : [];
    if (appsLoad.status === "rejected") problems.push(`Apps: ${apiErrorMessage(appsLoad.reason)}`);

    // ---------------------------------------------------------------- account
    const username = h("input", { class: "input", type: "text", autocomplete: "off", spellcheck: false, dataset: { createField: "username" } });
    const usernameField = formField({
      label: "Username",
      control: username,
      required: true,
      hint: "Letters, digits, dot, dash and underscore.",
    });
    const displayInput = h("input", { class: "input", type: "text", autocomplete: "off", dataset: { createField: "display" } });
    const displayField = formField({ label: "Display name (optional)", control: displayInput, hint: "Defaults to the username." });
    const role = h(
      "select",
      { class: "select", dataset: { createField: "role" } },
      h("option", { value: "user", selected: true }, "User"),
      h("option", { value: "admin" }, "Administrator"),
    );
    const roleField = formField({ label: "Role", control: role, hint: "Administrators can manage users, storage and system settings." });
    const quota = h("input", { class: "input", type: "number", min: "0", step: "1", value: "0", dataset: { createField: "quota" } });
    const quotaField = formField({
      label: "Storage quota (GiB)",
      control: quota,
      hint: "0 means unlimited. Applies to new uploads and file operations.",
    });
    const password = passwordField({
      label: "Initial password",
      autocomplete: "new-password",
      required: true,
      showStrength: true,
    });
    password.input.dataset.createField = "password";
    const activeSwitch = switchControl({
      label: "Account is active",
      checked: true,
      hint: "Inactive accounts cannot sign in until enabled.",
    });
    const forceChange = switchControl({
      label: "Require password change at next sign-in",
      checked: true,
      hint: "The person picks their own password after signing in with this one.",
    });

    // ---------------------------------------------------------------- groups
    const groupPicker = createEntityPicker({
      fetchPage: fetchGroupsPage,
      selected: [],
      onChange: () => updateCounts(),
      searchPlaceholder: "Search groups by name…",
      emptyText: "No groups found. Groups are created on the Groups tab.",
      ariaLabel: "Group membership",
    });

    // ---------------------------------------------------------------- direct rules
    const rulesEditor = renderDirectRulesEditor({
      shares,
      apps,
      rules: { folderRules: [], appRules: [] },
      onChange: () => updateCounts(),
    });

    function updateCounts(): void {
      const rules = rulesEditor.collect();
      pages.count("groups", groupPicker.selectedIds().length);
      pages.count("rules", rules.folderRules.length + rules.appRules.length);
    }

    // Administrators bypass groups and rules; say so instead of hiding them.
    const adminNote = (): HTMLElement =>
      h(
        "div",
        { class: "banner banner-info create-admin-note", hidden: true },
        h("span", { class: "banner-icon" }, iconSvg("shield", 16)),
        h(
          "div",
          { class: "banner-body" },
          h(
            "div",
            { class: "banner-message" },
            "Administrators always have full access. These choices are saved and take effect if the account becomes a regular user.",
          ),
        ),
      );
    const adminNotes = [adminNote(), adminNote()];
    role.addEventListener("change", () => {
      for (const note of adminNotes) note.hidden = role.value !== "admin";
    });

    const alert = h("div", { class: "banner banner-error", hidden: true, role: "alert" });
    const pages = dialogPages(
      [
        {
          id: "account",
          label: "Account",
          body: [
            h("div", { class: "form-grid-2" }, usernameField.el, displayField.el),
            h("div", { class: "form-grid-2" }, roleField.el, quotaField.el),
            h(
              "div",
              { class: "form-grid-2" },
              password.el,
              h("div", { class: "field" }, h("span", { class: "field-label" }, "Options"), activeSwitch.el, forceChange.el),
            ),
          ],
        },
        {
          id: "groups",
          label: "Groups",
          body: [
            h(
              "p",
              { class: "section-note muted" },
              "Groups give their members access to shared folders and apps. Pick any number; you can change them later.",
            ),
            adminNotes[0],
            groupPicker.el,
          ],
        },
        {
          id: "rules",
          label: "Direct rules",
          body: [
            h(
              "p",
              { class: "section-note muted" },
              "Optional rules for this account only, on top of its groups. Inherit uses what the groups and defaults allow; No Access always wins.",
            ),
            adminNotes[1],
            rulesEditor.el,
          ],
        },
      ],
      { top: [accessAvailability(problems), alert] },
    );
    pages.el.classList.add("user-editor", "user-create");

    const showAlert = (message: string): void => {
      alert.hidden = false;
      alert.textContent = message;
      alert.scrollIntoView({ block: "nearest" });
    };

    modal({
      title: "Add user",
      body: pages.el,
      wide: true,
      session: ctx.dialog("user-create"),
      onClose: () => {
        creating = false;
        groupPicker.dispose();
      },
      actions: [
        { label: "Cancel", variant: "ghost", onClick: () => {} },
        {
          label: "Create user",
          variant: "primary",
          keepOpen: true,
          onClick: async (close) => {
            alert.hidden = true;
            usernameField.setError(null);
            displayField.setError(null);
            quotaField.setError(null);
            password.setError(null);
            let firstInvalid: HTMLElement | null = null;
            const invalid = (setError: (message: string) => void, message: string | null, control: HTMLElement): void => {
              if (!message) return;
              setError(message);
              firstInvalid ??= control;
            };
            invalid((m) => usernameField.setError(m), validateUsername(username.value), username);
            invalid(
              (m) => displayField.setError(m),
              displayInput.value.trim() ? validateRequiredText(displayInput.value, "Display name", 64) : null,
              displayInput,
            );
            invalid((m) => quotaField.setError(m), validateGib(quota.value, { allowZero: true }), quota);
            invalid((m) => password.setError(m), validatePassword(password.value()), password.input);
            if (firstInvalid) {
              const target: HTMLElement = firstInvalid;
              pages.show("account");
              target.scrollIntoView({ block: "center" });
              target.focus({ preventScroll: true });
              return;
            }
            const name = username.value.trim();
            const rules = rulesEditor.collect();
            const groupIds = groupPicker.selectedIds();
            try {
              await ctx.api.post<User>("/api/users", {
                username: name,
                displayName: displayInput.value.trim() || undefined,
                role: role.value,
                password: password.value(),
                quotaBytes: gibToBytes(parseGib(quota.value)),
                active: activeSwitch.isChecked(),
                mustChangePassword: forceChange.isChecked(),
                groupIds,
                folderRules: rules.folderRules,
                appRules: rules.appRules,
              });
              const extras = [
                groupIds.length > 0 ? plural(groupIds.length, "group") : "",
                rules.folderRules.length + rules.appRules.length > 0
                  ? plural(rules.folderRules.length + rules.appRules.length, "direct rule")
                  : "",
              ].filter(Boolean);
              ctx.toast.success(`User ${name} created${extras.length > 0 ? ` · ${extras.join(" · ")}` : ""}`);
              close();
              page = 1;
              await refreshAdminCount();
              void load();
            } catch (error) {
              if (error instanceof ApiError && error.isConflict) {
                pages.show("account");
                usernameField.setError(apiErrorMessage(error));
                username.scrollIntoView({ block: "center" });
                username.focus({ preventScroll: true });
              } else {
                showAlert(apiErrorMessage(error));
              }
              throw error;
            }
          },
        },
      ],
    });
    window.setTimeout(() => username.focus(), 40);
  }

  function openEditModal(user: User): void {
    void openEditModalAsync(user);
  }

  function optionalAccessError(error: unknown): boolean {
    return (
      error instanceof ApiError &&
      (error.isNotFound || error.isNotImplemented || error.isUnavailable || error.status === 501)
    );
  }

  function normalizeRuleSignature(rules: AccessRules): string {
    return JSON.stringify({
      folders: [...(rules.folderRules ?? [])].sort((a, b) => a.shareName.localeCompare(b.shareName)),
      apps: [...(rules.appRules ?? [])].sort((a, b) => a.appId.localeCompare(b.appId)),
    });
  }

  let openingEditor = false;
  async function openEditModalAsync(user: User): Promise<void> {
    if (openAccessEditor || openingEditor) return;
    openingEditor = true;
    const isSelf = user.id === viewerId;
    const isLastAdminRole = adminCount === 1 && user.role === "admin" && user.active;

    let data: Awaited<ReturnType<typeof loadUserAccessData>>;
    try {
      data = await loadUserAccessData(ctx, user.id);
    } catch (error) {
      ctx.toast.error(apiErrorMessage(error));
      return;
    } finally {
      openingEditor = false;
    }
    const accessData = data;

    // ---------------------------------------------------------------- profile fields
    const displayInput = h("input", {
      class: "input",
      type: "text",
      value: user.displayName,
      autocomplete: "off",
      dataset: { editField: "display" },
    });
    const displayField = formField({ label: "Display name", control: displayInput, required: true });
    const role = h(
      "select",
      { class: "select" },
      h("option", { value: "user", selected: user.role === "user" }, "User"),
      h("option", { value: "admin", selected: user.role === "admin" }, "Administrator"),
    );
    const roleField = formField({ label: "Role", control: role });
    if (isSelf || isLastAdminRole) {
      role.disabled = true;
      roleField.hintEl?.remove();
      roleField.el.appendChild(
        h(
          "span",
          { class: "field-hint" },
          isSelf ? "You cannot change your own role." : "This is the only active administrator; the role is locked.",
        ),
      );
    }
    const activeSwitch = switchControl({ label: "Account is active", checked: user.active });
    if (isSelf || isLastAdminRole) {
      activeSwitch.input.disabled = true;
      if (isSelf) activeSwitch.el.title = "You cannot deactivate your own account.";
      if (isLastAdminRole) activeSwitch.el.title = "The last active administrator cannot be deactivated.";
    }
    const quotaShown = gibText(user.quotaBytes);
    const quota = h("input", {
      class: "input",
      type: "number",
      min: "0",
      step: "any",
      value: quotaShown,
      dataset: { editField: "quota" },
    });
    const quotaField = formField({ label: "Storage quota (GiB)", control: quota, hint: "0 means unlimited." });
    const forceChange = switchControl({
      label: "Require password change at next sign-in",
      checked: user.mustChangePassword,
    });

    // ------------------------------------------------------- group membership (F12)
    const membershipIds =
      accessData.membershipIds.length > 0 ? accessData.membershipIds : (user.groupIds ?? []);
    const membershipNames = new Map<number, string>();
    for (const group of accessData.membershipGroups) membershipNames.set(Number(group.id), group.name);
    for (const group of user.groups ?? []) membershipNames.set(Number(group.id), group.name);
    const initialMembershipOptions: PickerOption[] = membershipIds.map((id) => ({
      id,
      label: membershipNames.get(Number(id)) ?? `Group #${id}`,
    }));
    let groupPicker: EntityPicker | null = null;
    groupPicker = createEntityPicker({
      fetchPage: fetchGroupsPage,
      selected: initialMembershipOptions,
      onChange: () => {
        markDirty();
      },
      searchPlaceholder: "Search groups by name…",
      emptyText: "No groups match this search.",
      ariaLabel: "Group membership",
    });

    // -------------------------------------------------------------- direct overrides
    let baselineRules = normalizeRuleSignature(accessData.rules);
    let rulesEditor = renderDirectRulesEditor({
      shares: accessData.shares,
      apps: accessData.apps,
      rules: accessData.rules,
      onChange: () => markDirty(),
    });
    const rulesHost = h("div", { class: "rules-host" }, rulesEditor.el);

    // ---------------------------------------------------- effective access (F13)
    const effectivePanel: EffectiveAccessPanel = createEffectiveAccessPanel({
      ctx,
      userId: user.id,
    });
    const effectiveHost = h("div", { class: "effective-host" }, effectivePanel.el);

    // ----------------------------------------------------------------- dirty state
    let baselineMembership = JSON.stringify(
      (groupPicker ? groupPicker.selectedIds() : []).slice().sort((a, b) => a - b),
    );
    const readProfile = () => ({
      displayName: displayInput.value.trim(),
      role: role.disabled ? user.role : (role.value as User["role"]),
      active: activeSwitch.isChecked(),
      // The box shows a rounded number: left alone, the quota stays as it is.
      quotaBytes: quota.value === quotaShown ? user.quotaBytes : gibToBytes(parseGib(quota.value)),
      mustChangePassword: forceChange.isChecked(),
    });
    const signature = (): string =>
      JSON.stringify({
        profile: readProfile(),
        membership: (groupPicker ? groupPicker.selectedIds() : []).slice().sort((a, b) => a - b),
        rules: normalizeRuleSignature(rulesEditor.collect()),
      });
    let savedSignature = signature();

    function validationMessage(): string | null {
      const displayError = validateRequiredText(displayInput.value, "Display name", 64);
      if (displayError) return displayError;
      const quotaError = validateGib(quota.value, { allowZero: true });
      if (quotaError) return quotaError;
      const profile = readProfile();
      if (isLastAdminRole && (profile.role !== "admin" || !profile.active)) {
        return "The last active administrator cannot be demoted or disabled.";
      }
      return null;
    }

    let workflow: SaveWorkflow | null = null;
    let closing = false;
    /** What is set on each tab, so nothing hides behind one. */
    function paintCounts(): void {
      const rules = rulesEditor.collect();
      pages.count("groups", groupPicker?.selectedIds().length ?? 0);
      pages.count("rules", rules.folderRules.length + rules.appRules.length);
    }
    function markDirty(): void {
      if (!workflow || closing) return;
      paintCounts();
      workflow.markEdited();
      refreshDirty();
    }
    function refreshDirty(): void {
      // Once saved, the editor only waits to close.
      if (!workflow || closing || workflow.state === "saved") return;
      const dirty = signature() !== savedSignature;
      const invalid = validationMessage();
      if (dirty && invalid) workflow.setValidationError(invalid);
      else workflow.setDirty(dirty);
    }
    displayInput.addEventListener("input", markDirty);
    quota.addEventListener("input", markDirty);
    role.addEventListener("change", markDirty);
    activeSwitch.input.addEventListener("change", markDirty);
    forceChange.input.addEventListener("change", markDirty);

    // ---------------------------------------------------------------- conflict host
    const conflictHost = h("div", { class: "cp-conflict", hidden: true });
    const availability = accessAvailability(accessData.errors);

    function showConflict(message: string): void {
      conflictHost.hidden = false;
      conflictHost.replaceChildren(
        h(
          "div",
          { class: "banner banner-warn", role: "status" },
          h("span", { class: "banner-icon" }, iconSvg("warning", 16)),
          h(
            "div",
            { class: "banner-body" },
            h("div", { class: "banner-title" }, message),
            h("div", { class: "banner-message" }, "Your unsaved edits were kept. Reload to review the latest values (the draft is discarded)."),
            h(
              "div",
              { class: "row wrap" },
              h(
                "button",
                {
                  class: "btn btn-sm",
                  type: "button",
                  onClick: () => {
                    close();
                    void reloadUserAndReopen();
                  },
                },
                "Reload user",
              ),
              h(
                "button",
                { class: "btn btn-sm btn-subtle", type: "button", onClick: () => (conflictHost.hidden = true) },
                "Keep editing",
              ),
            ),
          ),
        ),
      );
    }

    async function reloadUserAndReopen(): Promise<void> {
      try {
        const page = await ctx.api.get<Page<User>>("/api/users", { page: 1, perPage: 100, q: user.username });
        const fresh = page.items.find((candidate) => candidate.id === user.id);
        if (!fresh) {
          ctx.toast.warning("This account is no longer available.");
          return;
        }
        await load();
        openEditModal(fresh);
      } catch (error) {
        ctx.toast.error(apiErrorMessage(error));
      }
    }

    async function refreshAccess(): Promise<void> {
      const fresh = await loadUserAccessData(ctx, user.id);
      if (!workflow?.isDirty()) {
        const freshNames = new Map<number, string>();
        for (const group of fresh.membershipGroups) freshNames.set(Number(group.id), group.name);
        for (const group of user.groups ?? []) freshNames.set(Number(group.id), group.name);
        const selected = fresh.membershipIds.map((id) => ({ id, label: freshNames.get(Number(id)) ?? `Group #${id}` }));
        groupPicker?.setSelected(selected);
        baselineMembership = JSON.stringify([...fresh.membershipIds].sort((a, b) => a - b));
        baselineRules = normalizeRuleSignature(fresh.rules);
        rulesEditor = renderDirectRulesEditor({
          shares: fresh.shares,
          apps: fresh.apps,
          rules: fresh.rules,
          onChange: () => markDirty(),
        });
        rulesHost.replaceChildren(rulesEditor.el);
        paintCounts();
        savedSignature = signature();
      }
      await effectivePanel.reload();
    }

    // ------------------------------------------------------------------- save FSM
    workflow = createSaveWorkflow<Awaited<ReturnType<typeof saveUser>>>(
      {
        save: async () => saveUser(),
        onSaved: () => {
          savedSignature = signature();
          baselineMembership = JSON.stringify((groupPicker ? groupPicker.selectedIds() : []).sort((a, b) => a - b));
          baselineRules = normalizeRuleSignature(rulesEditor.collect());
          void refreshAdminCount();
          void load(true);
          window.setTimeout(() => close(), 700);
        },
        // Not markDirty: that is for edits, and would clear a failed save's message.
        onStateChange: () => {
          queueMicrotask(() => refreshDirty());
        },
      },
    );
    const activeWorkflow = workflow;

    async function saveUser(): Promise<User> {
      const invalid = validationMessage();
      if (invalid) throw new Error(invalid);
      const profile = readProfile();
      const warnings: string[] = [];
      await ctx.api.patch<User>(`/api/users/${user.id}`, {
        displayName: profile.displayName,
        role: profile.role,
        active: profile.active,
        quotaBytes: profile.quotaBytes,
        mustChangePassword: profile.mustChangePassword,
      });
      const membershipIdsNow = groupPicker ? groupPicker.selectedIds() : [];
      const membershipNow = JSON.stringify(membershipIdsNow.slice().sort((a, b) => a - b));
      if (membershipNow !== baselineMembership) {
        try {
          await ctx.api.put(`/api/users/${user.id}/groups`, { groupIds: membershipIdsNow });
          baselineMembership = membershipNow;
        } catch (error) {
          if (!optionalAccessError(error)) throw error;
          warnings.push(`Group membership was not saved: ${apiErrorMessage(error)}`);
        }
      }
      const rulesNow = normalizeRuleSignature(rulesEditor.collect());
      if (rulesNow !== baselineRules) {
        try {
          await ctx.api.put<AccessRules>(`/api/users/${user.id}/access-rules`, rulesEditor.collect());
          baselineRules = rulesNow;
        } catch (error) {
          if (!optionalAccessError(error)) throw error;
          warnings.push(`Direct rules were not saved: ${apiErrorMessage(error)}`);
        }
      }
      if (warnings.length > 0) ctx.toast.warning(warnings.join(" · "));
      if (isSelf) {
        try {
          await ctx.refreshUser();
        } catch {
          /* the live access.changed event also refreshes the shell */
        }
      }
      return { ...user, ...profile } as User;
    }

    // ------------------------------------------------------------------ layout
    const identity = h(
      "div",
      { class: "identity identity-compact" },
      h("span", { class: "avatar avatar-sm" }, (user.displayName || user.username).slice(0, 1).toUpperCase()),
      h(
        "div",
        { class: "identity-text" },
        h("div", { class: "identity-name" }, user.displayName || user.username),
        h(
          "div",
          { class: "identity-meta small muted" },
          `@${user.username} · created ${formatDateTime(user.createdAt)} · last sign-in ${relativeTime(user.lastLoginAt)}`,
        ),
      ),
    );

    const note = (text: string): HTMLElement => h("p", { class: "section-note muted" }, text);
    const pages = dialogPages(
      [
        {
          id: "account",
          label: "Account",
          body: [
            identity,
            h("div", { class: "form-grid-2" }, displayField.el, roleField.el),
            h(
              "div",
              { class: "form-grid-2" },
              quotaField.el,
              h("div", { class: "field" }, h("span", { class: "field-label" }, "Options"), activeSwitch.el, forceChange.el),
            ),
          ],
        },
        {
          id: "groups",
          label: "Groups",
          body: [
            note("Groups give their members access to shared folders and apps. Changing membership changes everything those groups allow."),
            groupPicker?.el,
          ],
        },
        {
          id: "rules",
          label: "Direct rules",
          body: [
            note("These rules are for this account only, on top of its groups. Inherit removes the direct rule; No Access always wins."),
            rulesHost,
          ],
        },
        {
          id: "effective",
          label: "Effective access",
          body: [
            note("What this account can open right now, from its groups, direct rules and the defaults. Saved changes count; unsaved ones do not."),
            effectiveHost,
          ],
        },
      ],
      { top: [availability, conflictHost], footer: activeWorkflow.el },
    );
    pages.el.classList.add("user-editor");
    paintCounts();

    const cancelButton = h("button", { class: "btn btn-ghost", type: "button" }, "Cancel");
    cancelButton.addEventListener("click", () => close());
    activeWorkflow.el.querySelector(".appearance-actions-leading")?.append(cancelButton);

    const close = modal({
      title: `Edit ${user.username}`,
      body: pages.el,
      wide: true,
      session: ctx.dialog("user-edit", { userId: user.id, username: user.username }),
      onClose: () => {
        closing = true;
        openAccessEditor = null;
        activeWorkflow.dispose();
        groupPicker?.dispose();
        effectivePanel.dispose();
      },
    });

    openAccessEditor = {
      userId: user.id,
      isDirty: () => activeWorkflow.isDirty(),
      busy: () => activeWorkflow.state === "saving" || activeWorkflow.state === "saved",
      notifyExternalChange: (message?: string) => {
        if (activeWorkflow.state === "saving" || activeWorkflow.state === "saved") return;
        showConflict(message ?? "This account changed in another session.");
      },
      refreshAccess,
      reload: reloadUserAndReopen,
    };
    activeWorkflow.setDirty(false);
    window.setTimeout(() => displayInput.focus(), 40);
  }

  const nameOf = (user: User): unknown => ({ userId: user.id, username: user.username });
  const found = async (params: unknown): Promise<User | undefined> => (await savedUser(params)) ?? undefined;
  const openTwoFactor = sharedDialog(ctx, "user-2fa-reset", resetUserTwoFactor, nameOf, found);
  const openReset = sharedDialog(ctx, "user-password", openResetPasswordModal, nameOf, found);

  async function resetUserTwoFactor(user: User): Promise<void> {
    const ok = await confirmDialog({
      within: ctx.root,
      title: `Reset 2FA — ${user.username}`,
      message: `Disable two-factor authentication for @${user.username}? They will be able to sign in with their password only until they enroll again.`,
      confirmLabel: "Disable 2FA",
      danger: true,
    });
    if (!ok) return;
    try {
      await ctx.api.del(`/api/users/${user.id}/2fa`);
      ctx.toast.success(`Two-factor authentication disabled for ${user.username}`);
      reloadUsers.run();
    } catch (error) {
      ctx.toast.error(apiErrorMessage(error));
    }
  }

  function openResetPasswordModal(user: User): void {
    const password = passwordField({
      label: `New password for ${user.username}`,
      autocomplete: "new-password",
      required: true,
      showStrength: true,
    });
    const forceChange = switchControl({ label: "Require password change at next sign-in", checked: true });
    const alert = h("div", { class: "banner banner-error", hidden: true, role: "alert" });
    modal({
      within: ctx.root,
      title: `Reset password — ${user.username}`,
      body: h(
        "div",
        { class: "col" },
        h("p", { class: "muted small" }, "The new password is not shown again. Share it through a trusted channel."),
        password.el,
        forceChange.el,
        alert,
      ),
      actions: [
        { label: "Cancel", variant: "ghost", onClick: () => {} },
        {
          label: "Reset password",
          variant: "primary",
          keepOpen: true,
          onClick: async (close) => {
            alert.hidden = true;
            const policyError = validatePassword(password.value());
            if (policyError) {
              password.setError(policyError);
              return;
            }
            try {
              await ctx.api.post(`/api/users/${user.id}/password`, {
                password: password.value(),
                mustChangePassword: forceChange.isChecked(),
              });
              ctx.toast.success(`Password reset for ${user.username}`);
              close();
            } catch (error) {
              alert.hidden = false;
              alert.textContent = apiErrorMessage(error);
              throw error;
            }
          },
        },
      ],
    });
  }

  function openSessionsModal(user: User): void {
    const hostEl = h("div", { class: "modal-loading" }, h("span", { class: "spinner" }), h("span", { class: "muted" }, "Loading sessions…"));
    const refresh = async (quiet = false): Promise<void> => {
      if (!quiet) hostEl.replaceChildren(h("div", { class: "modal-loading" }, h("span", { class: "spinner" }), h("span", { class: "muted" }, "Loading sessions…")));
      try {
        const response = await ctx.api.get<UserSessionList | SessionInfo[]>(`/api/users/${user.id}/sessions`);
        const sessions = Array.isArray(response) ? response : response.items;
        hostEl.replaceChildren();
        if (sessions.length === 0) {
          hostEl.appendChild(h("div", { class: "table-empty" }, "No active sessions for this account."));
          return;
        }
        const list = h("div", { class: "session-list" });
        for (const session of sessions) {
          list.appendChild(
            h(
              "div",
              { class: "session-row" },
              h("span", { class: "session-icon" }, iconSvg("monitor", 18)),
              h(
                "div",
                { class: "session-main" },
                h("div", { class: "session-title" }, describeUserAgent(session.userAgent)),
                h(
                  "div",
                  { class: "session-meta small muted" },
                  `${session.ip || "unknown IP"} · last active ${relativeTime(session.lastSeenAt)} · expires ${formatDateTime(session.expiresAt)}`,
                ),
              ),
            ),
          );
        }
        hostEl.appendChild(list);
      } catch (error) {
        if (quiet) return;
        hostEl.replaceChildren(
          h(
            "div",
            { class: "error-state inline-state" },
            h("div", { class: "error-title" }, "Could not load sessions"),
            h("div", { class: "error-detail" }, apiErrorMessage(error)),
            h("button", { class: "btn btn-sm", type: "button", onClick: () => void refresh() }, "Retry"),
          ),
        );
      }
    };
    void refresh();
    const revokeAll = async (): Promise<void> => {
      const ok = await confirmDialog({
        title: "Revoke all sessions",
        message: `Sign out every active session for ${user.username}? They will need to sign in again.`,
        confirmLabel: "Revoke all",
        danger: true,
        session: ctx.dialog("user-sessions-revoke", { userId: user.id }),
      });
      if (!ok) return;
      try {
        await ctx.api.del(`/api/users/${user.id}/sessions`);
        ctx.toast.success("Sessions revoked");
        await refresh();
      } catch (error) {
        ctx.toast.error(apiErrorMessage(error));
      }
    };
    // The confirmation opens again over this list (a reload, another device).
    const stopRevoke = ctx.onDialog("user-sessions-revoke", (params) => {
      if (((params ?? {}) as { userId?: unknown }).userId === user.id) void revokeAll();
    });
    // Live: this account signing in or out anywhere.
    const liveRefresh = debounceTask(() => void refresh(true), 300);
    const stopLive = getRealtime(ctx.events).on<{ userId?: number }>("session.changed", (data) => {
      if (data?.userId === user.id) liveRefresh.run();
    });
    modal({
      title: `Active sessions — ${user.username}`,
      body: hostEl,
      session: ctx.dialog("user-sessions", { userId: user.id, username: user.username }),
      onClose: () => {
        stopRevoke();
        liveRefresh.cancel();
        stopLive();
      },
      actions: [
        {
          label: "Revoke all sessions",
          variant: "danger",
          keepOpen: true,
          onClick: () => revokeAll(),
        },
        { label: "Close", variant: "ghost", onClick: () => {} },
      ],
    });
  }

  async function deactivateUser(user: User): Promise<void> {
    const ok = await confirmDialog({
      title: "Disable account",
      message: `Disable ${user.username}? Their files are preserved, their sessions are revoked and they can no longer sign in. You can re-enable the account later.`,
      confirmLabel: "Disable account",
      danger: true,
      session: ctx.dialog("user-disable", { userId: user.id, username: user.username }),
    });
    if (!ok) return;
    try {
      await ctx.api.del(`/api/users/${user.id}`);
      ctx.toast.success(`${user.username} disabled`);
      await refreshAdminCount();
      void load();
    } catch (error) {
      ctx.toast.error(apiErrorMessage(error));
    }
  }

  async function enableUser(user: User): Promise<void> {
    try {
      await ctx.api.patch(`/api/users/${user.id}`, { active: true });
      ctx.toast.success(`${user.username} enabled`);
      void load();
    } catch (error) {
      ctx.toast.error(apiErrorMessage(error));
    }
  }

  const realtime = getRealtime(ctx.events);
  const reloadUsers = debounceTask(() => {
    void refreshAdminCount();
    void load(true);
  }, 350);
  // Sign-ins, lockouts and new passwords refresh the table; they are no
  // edit of the account, so an open access editor keeps quiet about them.
  const PASSIVE = new Set(["signed_in", "locked", "password"]);
  const unsubscribeUsers = realtime.on<{ userId: number; event: string }>("user.changed", (data) => {
    reloadUsers.run();
    if (data && !PASSIVE.has(data.event) && openAccessEditor && !openAccessEditor.busy() && data.userId === openAccessEditor.userId) {
      openAccessEditor.notifyExternalChange("This account was changed in another session.");
    }
  });
  const unsubscribeGroups = realtime.on<{ groupId?: number }>("group.changed", () => {
    reloadUsers.run();
    if (!openAccessEditor || openAccessEditor.busy()) return;
    if (openAccessEditor.isDirty()) {
      openAccessEditor.notifyExternalChange("A group or access rule changed in another session.");
    } else {
      void openAccessEditor.refreshAccess();
    }
  });
  const unsubscribeResync = realtime.onResync(() => {
    reloadUsers.run();
    if (openAccessEditor && !openAccessEditor.busy() && !openAccessEditor.isDirty()) void openAccessEditor.refreshAccess();
  });

  // Dialogs that were open (a reload, another device) open again.
  const savedUser = async (params: unknown): Promise<User | null> => {
    const wanted = (params ?? {}) as { userId?: unknown; username?: unknown };
    if (typeof wanted.userId !== "number" || typeof wanted.username !== "string") return null;
    const { userId, username } = wanted;
    try {
      const found = await ctx.api.get<Page<User>>("/api/users", { page: 1, perPage: 100, q: username });
      return found.items.find((candidate) => candidate.id === userId) ?? null;
    } catch {
      return null;
    }
  };
  const stopDialogs = [
    ctx.onDialog("user-create", () => openCreateModal()),
    ctx.onDialog("user-edit", (params) =>
      savedUser(params).then((user) => {
        if (user) openEditModal(user);
      }),
    ),
    ctx.onDialog("user-sessions", (params) =>
      savedUser(params).then((user) => {
        if (user) openSessionsModal(user);
      }),
    ),
    // Opens again only while the account is still enabled.
    ctx.onDialog("user-disable", (params) =>
      savedUser(params).then((user) => {
        if (user?.active) void deactivateUser(user);
      }),
    ),
  ];

  await refreshAdminCount();
  await load();

  return () => {
    for (const stop of stopDialogs) stop();
    reloadUsers.cancel();
    unsubscribeUsers();
    unsubscribeGroups();
    unsubscribeResync();
    openAccessEditor = null;
    loadToken += 1;
  };
}
