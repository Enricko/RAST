// What the pages of the Web Apps window share: where the window is, the apps
// it knows, and the actions on them.

import type { AppContext } from "../../core/app";
import type { ProjectView } from "./model";

/** Web Apps' own tabs of an app's page. */
export type OwnTab = "overview" | "deployments" | "domains" | "variables" | "database" | "logs" | "terminal" | "settings";

/**
 * A tab of an app's page: one of Web Apps' own, or one that another app adds
 * after them (`<app id>:<name>`, see core/web-app-tabs.ts).
 */
export type Tab = OwnTab | `${string}:${string}`;

/** Where the window is. */
export type Place =
  | { page: "home" }
  /** A new app, from this folder when one is given. */
  | { page: "new"; folder?: string }
  /** How domains reach this server; `back`: the app it was opened from. */
  | { page: "domains"; back?: string }
  /** `release`: the deployment whose build log is open. */
  | { page: "app"; id: string; tab: Tab; release?: number };

export interface Page {
  el: HTMLElement;
  /** Something changed on the server: show it, and leave what someone is typing alone. */
  update?(): void;
  /** Whether something typed here is not saved. */
  dirty?(): boolean;
  dispose?(): void;
}

/** A tab of an app's page; `foot` stays in view under it (Save). */
export interface TabPage extends Page {
  foot?: HTMLElement;
}

export interface Studio {
  ctx: AppContext;
  projects(): ProjectView[];
  find(id: string): ProjectView | undefined;
  /** `/api/studio/projects/<id>…` */
  path(id: string, rest?: string): string;
  /** Keep what the server answered about an app, and show it. */
  keep(project: ProjectView): void;
  /** POST to an app; its answer is kept. */
  change(id: string, rest: string, payload?: unknown): Promise<ProjectView>;
  deploy(id: string): Promise<ProjectView>;
  /** Go to a page; asks first when something typed here is not saved. */
  go(place: Place): Promise<boolean>;
  /** Run a button's action: busy while it runs, its error as a message. */
  act(button: HTMLButtonElement | null, work: () => Promise<unknown>): void;
  reload(): Promise<void>;
  /** Forget an app that was deleted. */
  forget(id: string): void;
  viewport: "desktop" | "tablet" | "mobile";
}
