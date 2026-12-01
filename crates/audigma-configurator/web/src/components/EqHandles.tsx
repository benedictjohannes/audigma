import { type PointerEvent, useEffect, useRef, useState } from "react";
import {
  type BandHandle,
  dragValues,
  type FilterValue,
  handleLabel,
  handlePoint,
  isClick,
  isTypingTarget,
  overrideSettled,
} from "../lib/eq";
import { MARGIN, type PlotScales } from "./EqPlot";

const BODY_R = 7;
const HIT_R = 11;
const RING_R = 11;

/** Where a dragged band is drawn until the draft shows the values written. */
export interface HandleOverride {
  index: number;
  freq_hz: number;
  gain_db?: number;
}

export interface DragValues {
  freq_hz: number;
  gain_db?: number;
}

/**
 * Drag state of the preset plot: the frozen dB range, the drawn-position override and the band
 * being dragged. `send` writes the values of band `i`; `key` is the coalescing key of that band.
 */
export function useBandDrag(
  send: (i: number, v: DragValues, key: string) => Promise<boolean>,
  filters: readonly FilterValue[],
  name: string,
) {
  const [frozen, setFrozen] = useState<[number, number] | null>(null);
  const [override, setOverride] = useState<HandleOverride | null>(null);
  const [active, setActive] = useState<number | null>(null);
  const activeRef = useRef<number | null>(null);
  const lastSent = useRef("");
  const seq = useRef(0);
  const refused = useRef(false);

  // The override ends once the draft shows it, or its band is gone.
  useEffect(() => {
    if (override === null || active !== null) return;
    const f = filters[override.index];
    if (f === undefined || overrideSettled(f, override)) setOverride(null);
  }, [filters, override, active]);

  return {
    frozen,
    override,
    active,
    onDragStart(i: number, freeze: [number, number]) {
      activeRef.current = i;
      lastSent.current = "";
      refused.current = false;
      setActive(i);
      setFrozen(freeze);
    },
    onDrag(i: number, v: DragValues) {
      const sig = `${v.freq_hz}/${v.gain_db}`;
      if (sig === lastSent.current) return;
      lastSent.current = sig;
      setOverride({ index: i, ...v });
      const id = ++seq.current;
      void send(i, v, `eq.presets.${name}.filters[${i}].band`).then((ok) => {
        if (id !== seq.current) return;
        if (ok) refused.current = false;
        else if (activeRef.current === null) setOverride(null);
        else refused.current = true;
      });
    },
    onDragEnd() {
      if (activeRef.current === null) return;
      activeRef.current = null;
      setActive(null);
      setFrozen(null);
      if (refused.current) setOverride(null);
    },
  };
}

export interface BandHandlesProps {
  handles: readonly BandHandle[];
  filters: readonly FilterValue[];
  scales: PlotScales;
  selected: number | null;
  override: HandleOverride | null;
  /** Band being dragged. */
  dragging: number | null;
  /** Presses do nothing (page locked). */
  disabled: boolean;
  onSelect: (i: number) => void;
  onDragStart: (i: number, freeze: [number, number]) => void;
  onDrag: (i: number, v: DragValues) => void;
  onDragEnd: () => void;
}

interface Press {
  pointerId: number;
  x: number;
  y: number;
  dx: number;
  dy: number;
  moved: boolean;
}

/** Plot-area px of a pointer event over a handle of the plot. */
function plotPoint(el: SVGGElement, e: { clientX: number; clientY: number }) {
  const svg = el.ownerSVGElement;
  if (svg === null) return null;
  const r = svg.getBoundingClientRect();
  return { x: e.clientX - r.left - MARGIN.left, y: e.clientY - r.top - MARGIN.top };
}

/** Round marker with the band number; hollow when the server left the filter out of the curve. */
function Marker(p: { h: BandHandle; x: number; y: number; ring: boolean }) {
  const { h } = p;
  const color = h.color ?? undefined;
  return (
    <g pointerEvents="none">
      {p.ring && (
        <circle
          cx={p.x}
          cy={p.y}
          r={RING_R}
          fill="none"
          strokeWidth={2}
          className="stroke-primary"
        />
      )}
      {h.hollow ? (
        <circle
          cx={p.x}
          cy={p.y}
          r={BODY_R}
          stroke={color}
          strokeWidth={2}
          className={h.color === null ? "fill-card stroke-fg" : "fill-card"}
        />
      ) : (
        <circle
          cx={p.x}
          cy={p.y}
          r={BODY_R}
          fill={color}
          strokeWidth={1.5}
          className={h.color === null ? "fill-fg stroke-card" : "stroke-card"}
        />
      )}
      <text
        x={p.x}
        y={p.y}
        dy="0.35em"
        textAnchor="middle"
        fontSize={9}
        className={`select-none ${h.hollow ? "fill-fg" : "fill-card"}`}
      >
        {h.index + 1}
      </text>
    </g>
  );
}

/** Draggable handles for the bands of a preset, drawn inside the plot area. */
export function BandHandles(p: BandHandlesProps) {
  const { scales: s } = p;
  const press = useRef<Press | null>(null);
  const shown = p.handles.map((h) => {
    const o = p.override;
    if (o === null || o.index !== h.index) return h;
    return { ...h, freq: o.freq_hz, db: o.gain_db ?? h.db };
  });

  const down = (e: PointerEvent<SVGGElement>, h: BandHandle) => {
    if (p.disabled || e.button !== 0 || press.current !== null) return;
    e.preventDefault();
    const focus = document.activeElement;
    if (isTypingTarget(focus) && focus instanceof HTMLElement) focus.blur();
    p.onSelect(h.index);
    const pt = plotPoint(e.currentTarget, e);
    if (pt === null) return;
    e.currentTarget.setPointerCapture(e.pointerId);
    const c = handlePoint(h, s);
    press.current = {
      pointerId: e.pointerId,
      x: e.clientX,
      y: e.clientY,
      dx: pt.x - c.x,
      dy: pt.y - c.y,
      moved: false,
    };
    p.onDragStart(h.index, [s.lo, s.hi]);
  };
  const move = (e: PointerEvent<SVGGElement>, h: BandHandle) => {
    const d = press.current;
    if (d === null || d.pointerId !== e.pointerId) return;
    if (!d.moved) {
      if (isClick(e.clientX - d.x, e.clientY - d.y)) return;
      d.moved = true;
    }
    const pt = plotPoint(e.currentTarget, e);
    if (pt === null) return;
    p.onDrag(h.index, dragValues(pt, d, h.gain, s));
  };
  const end = (e: PointerEvent<SVGGElement>) => {
    const d = press.current;
    if (d === null || d.pointerId !== e.pointerId) return;
    press.current = null;
    if (e.currentTarget.hasPointerCapture(e.pointerId)) {
      e.currentTarget.releasePointerCapture(e.pointerId);
    }
    p.onDragEnd();
  };

  const top = shown.find((h) => h.index === p.selected);
  const topPoint = top && handlePoint(top, s);
  return (
    <g>
      {shown.map((h) => {
        const c = handlePoint(h, s);
        const filter = p.filters[h.index];
        let cursor = h.gain ? "grab" : "ew-resize";
        if (p.disabled) cursor = "default";
        else if (p.dragging === h.index) cursor = "grabbing";
        return (
          // biome-ignore lint/a11y/useSemanticElements: an SVG group cannot be a <button>
          <g
            key={h.index}
            role="button"
            tabIndex={0}
            aria-label={handleLabel(filter ?? {}, h.index)}
            className="outline-none"
            style={{ touchAction: "none", cursor }}
            onFocus={() => p.onSelect(h.index)}
            onPointerDown={(e) => down(e, h)}
            onPointerMove={(e) => move(e, h)}
            onPointerUp={end}
            onPointerCancel={end}
            onLostPointerCapture={end}
          >
            <circle cx={c.x} cy={c.y} r={HIT_R} fill="transparent" />
            <Marker h={h} x={c.x} y={c.y} ring={false} />
          </g>
        );
      })}
      {top && topPoint && <Marker h={top} x={topPoint.x} y={topPoint.y} ring />}
    </g>
  );
}
