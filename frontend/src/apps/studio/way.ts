// The way from a domain to its app, as the last check found it: how far it
// is, what is in the way, and what to do about that, with the record and the
// lines to copy.

import { copyButton } from "../../core/components";
import { h } from "../../core/dom";
import { hint } from "../controlpanel/panel";
import { CLOUDFLARE, domainTodo, domainWay, type DomainRecord, type DomainSetup, type DomainTodo, type WebDomain } from "./model";
import { outButton, smallButton, stepsLine } from "./parts";

/** Makes a domain's record at Cloudflare. */
export type AddRecord = (button: HTMLButtonElement) => void;

const value = (label: string, text: string): HTMLElement => h("div", {}, h("dt", {}, label), h("dd", {}, h("code", {}, text), copyButton(text, `Copy: ${label.toLowerCase()}`)));

function recordView(record: DomainRecord, proxied: boolean): HTMLElement {
  return h("dl", { class: "st-record" }, value("Type", record.kind), value("Name", record.name), value("Value", record.value), proxied ? h("div", {}, h("dt", {}, "Proxy"), h("dd", {}, "On")) : null);
}

/** What to do, with what there is to copy and where it is done. */
export function todoView(todo: DomainTodo, record: DomainRecord | null = null, addRecord: AddRecord | null = null): HTMLElement[] {
  const atCloudflare = todo.cloudflare === "records";
  const buttons = [
    todo.record && atCloudflare && addRecord ? smallButton("Let RAST add it", addRecord, { primary: true }) : null,
    todo.cloudflare ? outButton(CLOUDFLARE[todo.cloudflare], "Open Cloudflare", { title: "Opens Cloudflare's dashboard in a new tab" }) : null,
  ].filter((one) => one !== null);
  return [
    todo.steps.length > 1 ? h("ol", {}, ...todo.steps.map((step) => h("li", {}, step))) : todo.steps.length ? h("p", {}, todo.steps[0]!) : null,
    todo.record && record ? recordView(record, atCloudflare) : null,
    todo.lines.length ? h("dl", { class: "st-record is-lines" }, ...todo.lines.map((line) => value(line.label, line.text))) : null,
    buttons.length ? h("div", { class: "st-buttons" }, ...buttons) : null,
    todo.note ? hint(todo.note) : null,
  ].filter((one) => one !== null);
}

/** A domain that waits: its steps in a line, and the one to do now. */
export function wayView(d: WebDomain, setup: DomainSetup, options: { base?: boolean; addRecord: AddRecord; problem?: string | undefined }): HTMLElement {
  return h(
    "div",
    { class: "st-way" },
    stepsLine(domainWay(d, setup), `The way to ${d.domain}`),
    d.detail ? h("div", { class: "st-way-now" }, h("p", { class: "st-way-why" }, d.detail), options.problem ? h("p", { class: "st-error" }, options.problem) : null, ...todoView(domainTodo(d, setup, options.base), d.record, options.addRecord)) : null,
  );
}
