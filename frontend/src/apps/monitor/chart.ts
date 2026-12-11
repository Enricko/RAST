// Resource Monitor charts: a dependency-free line/area chart. Lines are SVG
// paths stretched to the box (non-scaling strokes); axis labels, the hover
// line and the tooltip are HTML on top, so text never stretches with the box.
// The math lives in exported pure functions for tests.

import { clear, h } from "../../core/dom";
import type { ChartData } from "./model";

const SVG_NS = "http://www.w3.org/2000/svg";
/** The path's coordinate box; the SVG stretches it to the chart's size. */
const VIEW_W = 1000;
const VIEW_H = 100;

export interface ChartSeries {
  key: string;
  label: string;
  /** A CSS colour, normally a theme variable. */
  color: string;
  /** Fill under the line. */
  area?: boolean;
  /** A thin dashed line (such as CPU peaks). */
  dashed?: boolean;
}

export interface ChartOptions {
  series: ChartSeries[];
  /** Value text for axis labels and the tooltip. */
  format: (value: number) => string;
  /** A fixed top of the scale (100 for percentages). */
  fixedMax?: number;
  /** Accessible name. */
  label: string;
  height?: number;
}

/**
 * A round top for the scale and its gridline values: 0 and three steps,
 * each step 1, 2 or 5 times a power of ten (or of 1024 for byte values that
 * are large, since the labels show binary units).
 */
export function niceScale(max: number, steps = 4): { max: number; ticks: number[] } {
  if (!Number.isFinite(max) || max <= 0) return { max: 1, ticks: [0, 0.25, 0.5, 0.75, 1] };
  const raw = max / steps;
  const power = Math.pow(10, Math.floor(Math.log10(raw)));
  const unit = [1, 2, 2.5, 5, 10].map((m) => m * power).find((step) => step >= raw) ?? 10 * power;
  const top = unit * steps;
  return { max: top, ticks: Array.from({ length: steps + 1 }, (_, i) => unit * i) };
}

/** An SVG path through `values`, spread across the box, with `max` at the top. */
export function linePath(values: number[], max: number, width = VIEW_W, height = VIEW_H): string {
  if (values.length === 0) return "";
  const top = max > 0 ? max : 1;
  const step = values.length > 1 ? width / (values.length - 1) : 0;
  return values
    .map((value, i) => {
      const v = Math.min(top, Math.max(0, Number.isFinite(value) ? value : 0));
      const x = values.length > 1 ? i * step : width / 2;
      const y = height - (v / top) * height;
      return `${i === 0 ? "M" : "L"}${x.toFixed(1)},${y.toFixed(2)}`;
    })
    .join("");
}

/** The same line closed down to the base, for a filled area. */
export function areaPath(values: number[], max: number, width = VIEW_W, height = VIEW_H): string {
  const line = linePath(values, max, width, height);
  if (!line) return "";
  const last = values.length > 1 ? width : width / 2;
  const first = values.length > 1 ? 0 : width / 2;
  return `${line}L${last.toFixed(1)},${height}L${first.toFixed(1)},${height}Z`;
}

/** The point nearest to a horizontal position (0 = left edge, 1 = right). */
export function indexAt(fraction: number, count: number): number {
  if (count <= 1) return 0;
  const f = Math.min(1, Math.max(0, fraction));
  return Math.round(f * (count - 1));
}

/** Time label for an axis or tooltip: clock time for short spans, day and time for a week, date for a month. */
export function timeLabel(ts: number, spanMs: number, withTime = false): string {
  const d = new Date(ts);
  const clock = `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
  if (spanMs <= 2 * 86_400_000) return clock;
  const day = d.toLocaleDateString(undefined, spanMs <= 8 * 86_400_000 ? { weekday: "short", day: "numeric" } : { month: "short", day: "numeric" });
  return withTime ? `${day} ${clock}` : day;
}

/** Evenly spaced indexes for `count` axis labels. */
export function tickIndexes(length: number, count = 5): number[] {
  if (length <= 0) return [];
  if (length === 1) return [0];
  const n = Math.min(count, length);
  const out: number[] = [];
  for (let i = 0; i < n; i++) out.push(Math.round((i * (length - 1)) / (n - 1)));
  return [...new Set(out)];
}

/** A chart that can be fed new data in place. */
export class LineChart {
  readonly el: HTMLElement;
  private readonly opts: ChartOptions;
  private readonly svg: SVGSVGElement;
  private readonly grid: SVGGElement;
  private readonly yAxis: HTMLElement;
  private readonly xAxis: HTMLElement;
  private readonly hoverLine: HTMLElement;
  private readonly tip: HTMLElement;
  private readonly empty: HTMLElement;
  private readonly plot: HTMLElement;
  private readonly paths = new Map<string, { line: SVGPathElement; area: SVGPathElement | null }>();
  private data: ChartData = { ts: [], series: {} };
  private spanMs = 3_600_000;
  private max = 1;

  constructor(opts: ChartOptions) {
    this.opts = opts;
    this.svg = document.createElementNS(SVG_NS, "svg");
    this.svg.setAttribute("viewBox", `0 0 ${VIEW_W} ${VIEW_H}`);
    this.svg.setAttribute("preserveAspectRatio", "none");
    this.svg.setAttribute("aria-hidden", "true");
    this.svg.classList.add("mon-chart-svg");
    this.grid = document.createElementNS(SVG_NS, "g");
    this.grid.classList.add("mon-chart-gridlines");
    this.svg.appendChild(this.grid);
    for (const s of opts.series) {
      let area: SVGPathElement | null = null;
      if (s.area) {
        area = document.createElementNS(SVG_NS, "path");
        area.classList.add("mon-chart-area");
        area.style.fill = s.color;
        this.svg.appendChild(area);
      }
      const line = document.createElementNS(SVG_NS, "path");
      line.classList.add("mon-chart-line");
      if (s.dashed) line.classList.add("is-dashed");
      line.style.stroke = s.color;
      line.setAttribute("vector-effect", "non-scaling-stroke");
      this.svg.appendChild(line);
      this.paths.set(s.key, { line, area });
    }
    this.yAxis = h("div", { class: "mon-chart-y", ariaHidden: true });
    this.xAxis = h("div", { class: "mon-chart-x", ariaHidden: true });
    this.hoverLine = h("div", { class: "mon-chart-hover hidden" });
    this.tip = h("div", { class: "mon-chart-tip hidden", role: "status" });
    this.empty = h("div", { class: "mon-chart-empty small muted hidden" }, "No history yet for this period.");
    this.plot = h("div", { class: "mon-chart-plot" }, this.svg, this.hoverLine, this.tip, this.empty);
    if (opts.height) this.plot.style.height = `${opts.height}px`;
    this.plot.addEventListener("pointermove", (event) => this.hover(event));
    this.plot.addEventListener("pointerleave", () => this.unhover());
    const legend = h(
      "div",
      { class: "mon-chart-legend" },
      ...opts.series.map((s) =>
        h("span", { class: "mon-legend-item" }, h("span", { class: `mon-legend-swatch${s.dashed ? " is-dashed" : ""}`, style: `--swatch:${s.color}` }), s.label),
      ),
    );
    this.el = h(
      "figure",
      { class: "mon-chart", role: "img", ariaLabel: opts.label },
      h("div", { class: "mon-chart-body" }, this.yAxis, this.plot),
      this.xAxis,
      opts.series.length > 1 ? legend : null,
    );
  }

  /** Replace the data; `spanMs` picks the time label style. */
  set(data: ChartData, spanMs: number): void {
    this.data = data;
    this.spanMs = spanMs;
    let peak = 0;
    for (const s of this.opts.series) for (const v of data.series[s.key] ?? []) if (Number.isFinite(v) && v > peak) peak = v;
    const scale = this.opts.fixedMax ? { max: this.opts.fixedMax, ticks: [0, 25, 50, 75, 100].map((p) => (p / 100) * this.opts.fixedMax!) } : niceScale(peak * 1.1);
    this.max = scale.max;
    for (const s of this.opts.series) {
      const values = data.series[s.key] ?? [];
      const paths = this.paths.get(s.key);
      if (!paths) continue;
      paths.line.setAttribute("d", linePath(values, scale.max));
      paths.area?.setAttribute("d", areaPath(values, scale.max));
    }
    while (this.grid.firstChild) this.grid.firstChild.remove();
    clear(this.yAxis);
    for (const tick of [...scale.ticks].reverse()) {
      const y = VIEW_H - (tick / scale.max) * VIEW_H;
      const line = document.createElementNS(SVG_NS, "line");
      line.setAttribute("x1", "0");
      line.setAttribute("x2", String(VIEW_W));
      line.setAttribute("y1", y.toFixed(2));
      line.setAttribute("y2", y.toFixed(2));
      line.setAttribute("vector-effect", "non-scaling-stroke");
      this.grid.appendChild(line);
      this.yAxis.appendChild(h("span", {}, this.opts.format(tick)));
    }
    clear(this.xAxis);
    for (const i of tickIndexes(data.ts.length, 5)) {
      const left = data.ts.length > 1 ? (i / (data.ts.length - 1)) * 100 : 50;
      const label = h("span", {}, timeLabel(data.ts[i] ?? 0, spanMs));
      label.style.left = `${left}%`;
      this.xAxis.appendChild(label);
    }
    this.empty.classList.toggle("hidden", data.ts.length > 1);
    if (!this.hoverLine.classList.contains("hidden")) this.unhover();
  }

  private hover(event: PointerEvent): void {
    const count = this.data.ts.length;
    if (count < 2) return;
    const rect = this.plot.getBoundingClientRect();
    if (rect.width <= 0) return;
    const index = indexAt((event.clientX - rect.left) / rect.width, count);
    const left = (index / (count - 1)) * 100;
    this.hoverLine.style.left = `${left}%`;
    this.hoverLine.classList.remove("hidden");
    clear(this.tip);
    this.tip.appendChild(h("div", { class: "mon-chart-tip-time" }, timeLabel(this.data.ts[index] ?? 0, this.spanMs, true)));
    for (const s of this.opts.series) {
      const value = this.data.series[s.key]?.[index];
      if (value === undefined) continue;
      this.tip.appendChild(
        h(
          "div",
          { class: "mon-chart-tip-row" },
          h("span", { class: `mon-legend-swatch${s.dashed ? " is-dashed" : ""}`, style: `--swatch:${s.color}` }),
          h("span", {}, s.label),
          h("strong", {}, this.opts.format(value)),
        ),
      );
    }
    this.tip.classList.remove("hidden");
    // Keep the tooltip inside the plot: right of the line on the left half.
    this.tip.classList.toggle("is-left", left > 55);
    this.tip.style.left = `${left}%`;
  }

  private unhover(): void {
    this.hoverLine.classList.add("hidden");
    this.tip.classList.add("hidden");
  }

  /** The current top of the scale (for tests and callers that label it). */
  get scaleMax(): number {
    return this.max;
  }
}

/** A ring gauge: `percent` of the circle filled, coloured by level. */
export function ringGauge(percent: number, levelName: string, label: string): SVGSVGElement {
  const svg = document.createElementNS(SVG_NS, "svg");
  svg.setAttribute("viewBox", "0 0 36 36");
  svg.classList.add("mon-ring", `is-${levelName}`);
  svg.setAttribute("role", "img");
  svg.setAttribute("aria-label", label);
  const track = document.createElementNS(SVG_NS, "circle");
  track.setAttribute("cx", "18");
  track.setAttribute("cy", "18");
  track.setAttribute("r", "15.9155");
  track.classList.add("mon-ring-track");
  const bar = document.createElementNS(SVG_NS, "circle");
  bar.setAttribute("cx", "18");
  bar.setAttribute("cy", "18");
  bar.setAttribute("r", "15.9155");
  bar.classList.add("mon-ring-bar");
  const p = Math.min(100, Math.max(0, Number.isFinite(percent) ? percent : 0));
  // r = 100 / (2π): the circumference is 100, so the dash is the percentage.
  bar.setAttribute("stroke-dasharray", `${p.toFixed(1)} 100`);
  svg.append(track, bar);
  return svg;
}
