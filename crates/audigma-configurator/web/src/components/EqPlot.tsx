import { type ReactNode, useEffect, useId, useRef, useState } from "react";
import {
  type ChannelView,
  type Curve,
  type CurveStyle,
  channelLabel,
  curvePath,
  dbOfY,
  dbRange,
  dbTicks,
  FREQ_TICKS,
  freqLabel,
  freqLabelShown,
  freqOfX,
  type LegendEntry,
  positionColor,
  xOfFreq,
  yOfDb,
} from "../lib/eq";
import { control } from "./Form";

/** Scales of the plot area (excluding the axis margins). */
export interface PlotScales {
  width: number;
  height: number;
  lo: number;
  hi: number;
  x: (f: number) => number;
  y: (db: number) => number;
  freq: (x: number) => number;
  db: (y: number) => number;
}

export interface EqPlotProps {
  freqs: readonly number[];
  curves: readonly Curve[];
  /** Height of the plot area in px (the axis margins come on top). */
  height: number;
  /** Frozen [lo, hi]; default `dbRange(curves)`. */
  range?: [number, number];
  /** Draw every curve muted (bypassed). */
  greyed?: boolean;
  /** Centered text over the grid. */
  message?: string;
  ariaLabel: string;
  /** Rendered inside the plot-area `<g>`, above the curves. */
  svgOverlay?: (s: PlotScales) => ReactNode;
  /** Rendered in a wrapper aligned with the plot area (for popovers). */
  htmlOverlay?: (s: PlotScales) => ReactNode;
}

export const MARGIN = { left: 40, right: 12, top: 8, bottom: 20 };
const INITIAL_WIDTH = 600;
const MINOR_TICKS = [
  30, 40, 60, 70, 80, 90, 300, 400, 600, 700, 800, 900, 3000, 4000, 6000, 7000, 8000, 9000,
];

export const DASH: Record<CurveStyle, string | undefined> = {
  solid: undefined,
  dashed: "6 4",
  dotted: "2 3",
};

/** Builds the scales of a plot area; `x`/`y` are bound to its size and range. */
export function plotScales(width: number, height: number, lo: number, hi: number): PlotScales {
  return {
    width,
    height,
    lo,
    hi,
    x: (f) => xOfFreq(f, width),
    y: (db) => yOfDb(db, lo, hi, height),
    freq: (x) => freqOfX(x, width),
    db: (y) => dbOfY(y, lo, hi, height),
  };
}

export function EqPlot(p: EqPlotProps) {
  const { height, curves } = p;
  const box = useRef<HTMLDivElement>(null);
  const [outer, setOuter] = useState(INITIAL_WIDTH + MARGIN.left + MARGIN.right);
  const clip = useId();
  useEffect(() => {
    const el = box.current;
    if (!el) return;
    const ro = new ResizeObserver(() => setOuter(el.clientWidth));
    ro.observe(el);
    setOuter(el.clientWidth);
    return () => ro.disconnect();
  }, []);

  const width = Math.max(1, outer - MARGIN.left - MARGIN.right);
  const [lo, hi] = p.range ?? dbRange(curves);
  const s = plotScales(width, height, lo, hi);
  const ticks = dbTicks(lo, hi);
  return (
    <div ref={box} className="relative w-full">
      <svg
        role="img"
        aria-label={p.ariaLabel}
        width={outer}
        height={height + MARGIN.top + MARGIN.bottom}
        className="block"
      >
        <defs>
          <clipPath id={clip}>
            <rect x={0} y={0} width={width} height={height} />
          </clipPath>
        </defs>
        <g transform={`translate(${MARGIN.left},${MARGIN.top})`}>
          {MINOR_TICKS.map((f) => (
            <line
              key={f}
              x1={s.x(f)}
              x2={s.x(f)}
              y1={0}
              y2={height}
              className="stroke-line-soft"
              strokeOpacity={0.5}
            />
          ))}
          {FREQ_TICKS.map((f) => (
            <g key={f}>
              <line x1={s.x(f)} x2={s.x(f)} y1={0} y2={height} className="stroke-line-soft" />
              {freqLabelShown(f, width) && (
                <text
                  x={s.x(f)}
                  y={height + 14}
                  textAnchor="middle"
                  className="fill-muted"
                  fontSize={11}
                >
                  {freqLabel(f)}
                </text>
              )}
            </g>
          ))}
          {ticks.map((db) => (
            <g key={db}>
              <line
                x1={0}
                x2={width}
                y1={s.y(db)}
                y2={s.y(db)}
                className={db === 0 ? "stroke-line" : "stroke-line-soft"}
                strokeWidth={db === 0 ? 1.5 : 1}
              />
              <text
                x={-6}
                y={s.y(db)}
                dy="0.32em"
                textAnchor="end"
                className="fill-muted"
                fontSize={11}
              >
                {db}
              </text>
            </g>
          ))}
          <rect x={0} y={0} width={width} height={height} fill="none" className="stroke-line" />
          <g clipPath={`url(#${clip})`}>
            {curves.map((c) => (
              <path
                key={c.key}
                d={curvePath(p.freqs, c.magnitudeDb, s)}
                fill="none"
                stroke={p.greyed ? undefined : c.color}
                className={p.greyed ? "stroke-muted" : undefined}
                strokeOpacity={p.greyed ? 0.6 : 1}
                strokeWidth={2}
                strokeDasharray={DASH[c.style]}
                strokeLinejoin="round"
              />
            ))}
          </g>
          {p.message && (
            <text
              x={width / 2}
              y={height / 2}
              textAnchor="middle"
              dy="0.32em"
              className="fill-muted"
              fontSize={13}
            >
              {p.message}
            </text>
          )}
          {p.svgOverlay?.(s)}
        </g>
      </svg>
      {p.htmlOverlay && (
        <div
          className="pointer-events-none absolute"
          style={{ left: MARGIN.left, top: MARGIN.top, width, height }}
        >
          {p.htmlOverlay(s)}
        </div>
      )}
    </div>
  );
}

export interface ChannelViewToggleProps {
  positions: readonly string[];
  view: ChannelView;
  onChange: (view: ChannelView) => void;
}

/** `All` and one button per position, colored like the curves; hidden below two positions. */
export function ChannelViewToggle(p: ChannelViewToggleProps) {
  if (p.positions.length < 2) return null;
  return (
    <fieldset aria-label="Channel view" className="m-0 flex flex-wrap gap-1 border-0 p-0">
      <button
        type="button"
        aria-pressed={p.view === "all"}
        onClick={() => p.onChange("all")}
        className={`${control} h-7 px-2 ${p.view === "all" ? "border-primary bg-primary-bg text-primary" : ""}`}
      >
        All
      </button>
      {p.positions.map((pos) => (
        <button
          key={pos}
          type="button"
          aria-pressed={p.view === pos}
          title={pos}
          onClick={() => p.onChange(pos)}
          className={`${control} h-7 px-2 ${p.view === pos ? "bg-primary-bg" : ""}`}
          style={{ borderColor: positionColor(p.positions, pos) }}
        >
          {channelLabel(p.positions, pos)}
        </button>
      ))}
    </fieldset>
  );
}

/**
 * Runs `load` on mount and whenever `key` or `draft` change; the newest request wins, older answers and
 * errors are dropped. Keeps the previous answer while a new one is pending.
 */
export function useLatest<T>(load: () => Promise<T>, key: string, draft: unknown): T | null {
  const [value, setValue] = useState<T | null>(null);
  const latest = useRef(0);
  // biome-ignore lint/correctness/useExhaustiveDependencies: `load` is rerun only when `key` or `draft` changes
  useEffect(() => {
    const id = ++latest.current;
    load()
      .then((x) => {
        if (id === latest.current) setValue(x);
      })
      .catch(() => undefined);
  }, [key, draft]);
  return value;
}

/** Line samples with labels; `greyed` draws them muted like bypassed curves. */
export function Legend(p: { entries: LegendEntry[]; greyed?: boolean }) {
  if (p.entries.length === 0) return null;
  return (
    <ul className="m-0 flex list-none flex-wrap gap-x-4 gap-y-1 p-0 text-sm text-muted">
      {p.entries.map((e) => (
        <li key={e.key} className="flex items-center gap-1.5">
          <svg width={24} height={8} aria-hidden>
            <line
              x1={0}
              x2={24}
              y1={4}
              y2={4}
              stroke={p.greyed ? undefined : e.color}
              className={p.greyed ? "stroke-muted" : undefined}
              strokeOpacity={p.greyed ? 0.6 : 1}
              strokeWidth={2}
              strokeDasharray={DASH[e.style]}
            />
          </svg>
          {e.label}
        </li>
      ))}
    </ul>
  );
}
