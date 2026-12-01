import { type MouseEvent, type PointerEvent, useEffect, useRef, useState } from "react";
import {
  type BandHandle,
  type BandValues,
  dragValues,
  type FilterValue,
  handleLabel,
  handlePoint,
  isClick,
  type StepSize,
  stepSize,
  stepValue,
  wheelSteps,
  withValues,
} from "../lib/eq";
import { MARGIN, type PlotScales } from "./EqPlot";

const BODY_R = 7;
const HIT_R = 11;
const RING_R = 11;

/** The values last written for one band: drawn (freq, gain) and the start of the next step. */
export interface HandleOverride {
  index: number;
  values: BandValues;
}

/**
 * Edit state of the preset plot: the frozen dB range, the override of the band last written and
 * the band being dragged. Drag, arrow nudges and the wheel all go through `write`; `send` writes
 * the values of band `i`, `key` being the coalescing key of that band.
 */
export function useBandEdits(
  send: (i: number, v: BandValues, key: string) => Promise<boolean>,
  filters: readonly FilterValue[],
  name: string,
) {
  const [frozen, setFrozen] = useState<[number, number] | null>(null);
  const [override, setOverride] = useState<HandleOverride | null>(null);
  const [active, setActive] = useState<number | null>(null);
  const activeRef = useRef<number | null>(null);
  const overrideRef = useRef<HandleOverride | null>(null);
  const filtersRef = useRef(filters);
  filtersRef.current = filters;
  const lastSent = useRef("");
  const seq = useRef(0);
  /** The latest write has resolved (accepted or not), so the draft holds the truth again. */
  const done = useRef(true);

  const replace = (o: HandleOverride | null) => {
    overrideRef.current = o;
    setOverride(o);
  };

  /**
   * Writes `values` for band `i`. Sends every value still in the override, not only the new
   * ones: the queue replaces a waiting write of the same band with this one, so a partial write
   * would drop the fields of the one it replaces.
   */
  const write = (i: number, values: BandValues) => {
    const prev = overrideRef.current;
    const merged = prev?.index === i ? { ...prev.values, ...values } : values;
    replace({ index: i, values: merged });
    const id = ++seq.current;
    done.current = false;
    return send(i, merged, `eq.presets.${name}.filters[${i}].band`).then((ok) => {
      if (id !== seq.current) return ok;
      done.current = true;
      // `edit` sets the new draft before it resolves, so the draft now shows the band (or the
      // refusal left it as it was); keeping the override longer could hide a later table edit.
      if (activeRef.current === null) replace(null);
      return ok;
    });
  };

  /** Filter `i` with the values written but not yet shown laid over the draft's. */
  const startFilter = (i: number): FilterValue => {
    const o = overrideRef.current;
    return withValues(filtersRef.current[i] ?? {}, o !== null && o.index === i ? o.values : null);
  };

  return {
    frozen,
    override,
    active,
    write,
    startFilter,
    /** `steps` wheel steps of Q (sign = direction) from the start value of band `i`. */
    stepQ(i: number, steps: number, size: StepSize) {
      const start = startFilter(i).q;
      let q = typeof start === "number" && Number.isFinite(start) ? start : null;
      const direction = steps > 0 ? 1 : -1;
      for (let n = 0; n < Math.abs(steps); n += 1) {
        const next = stepValue("q", q, direction, size);
        if (next === q) break;
        q = next;
      }
      if (q !== null && q !== start) void write(i, { q });
    },
    onDragStart(i: number, freeze: [number, number]) {
      activeRef.current = i;
      lastSent.current = "";
      setActive(i);
      setFrozen(freeze);
    },
    onDrag(i: number, v: BandValues) {
      const sig = `${v.freq_hz}/${v.gain_db}`;
      if (sig === lastSent.current) return;
      lastSent.current = sig;
      void write(i, v);
    },
    onDragEnd() {
      if (activeRef.current === null) return;
      activeRef.current = null;
      setActive(null);
      setFrozen(null);
      if (done.current) replace(null);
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
  /** Why a double-click on the empty plot adds nothing; null = it adds a band. */
  addRefusal: string | null;
  onSelect: (i: number) => void;
  /** A click (press and release in place) or right-click on handle `i`. */
  onOpen: (i: number) => void;
  /** A click on the empty plot. */
  onClear: () => void;
  /** A double-click on the empty plot, at this frequency and gain. */
  onAdd: (freq: number, db: number) => void;
  /** The wheel stepped Q of band `i` by `steps` (sign = direction). */
  onStepQ: (i: number, steps: number, size: StepSize) => void;
  onDragStart: (i: number, freeze: [number, number]) => void;
  onDrag: (i: number, v: BandValues) => void;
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
function plotPoint(el: SVGElement, e: { clientX: number; clientY: number }) {
  const svg = el.ownerSVGElement;
  if (svg === null) return null;
  const r = svg.getBoundingClientRect();
  return { x: e.clientX - r.left - MARGIN.left, y: e.clientY - r.top - MARGIN.top };
}

/** `h` as drawn: with the freq and gain written for it but not yet rendered. */
export function drawn(h: BandHandle, override: HandleOverride | null): BandHandle {
  if (override === null || override.index !== h.index) return h;
  return {
    ...h,
    freq: override.values.freq_hz ?? h.freq,
    db: override.values.gain_db ?? h.db,
  };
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
  const shown = p.handles.map((h) => drawn(h, p.override));

  const root = useRef<SVGGElement>(null);
  const accum = useRef(0);
  const wheelBand = useRef<number | null>(null);
  const wheelHandler = useRef((_e: WheelEvent) => {});
  wheelHandler.current = (e) => {
    const hit = e.target instanceof Element ? e.target.closest("[data-band]") : null;
    if (hit === null || p.disabled) return;
    const i = Number(hit.getAttribute("data-band"));
    e.preventDefault();
    if (wheelBand.current !== i) accum.current = 0;
    wheelBand.current = i;
    const r = wheelSteps(accum.current, e);
    accum.current = r.accum;
    p.onSelect(i);
    if (r.steps !== 0) p.onStepQ(i, r.steps, stepSize(e));
  };
  useEffect(() => {
    const el = root.current;
    if (!el) return;
    const on = (e: WheelEvent) => wheelHandler.current(e);
    el.addEventListener("wheel", on, { passive: false });
    return () => el.removeEventListener("wheel", on);
  }, []);

  const addAt = (e: MouseEvent<SVGRectElement>) => {
    if (p.disabled || p.addRefusal !== null) return;
    const pt = plotPoint(e.currentTarget, e);
    if (pt !== null) p.onAdd(s.freq(pt.x), s.db(pt.y));
  };

  const down = (e: PointerEvent<SVGGElement>, h: BandHandle) => {
    if (p.disabled || e.button !== 0 || press.current !== null) return;
    e.preventDefault();
    // The press's own focus move is prevented (no text selection); focusing the handle instead
    // commits a field being typed in (its blur) and puts the keyboard on the band.
    e.currentTarget.focus({ preventScroll: true });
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
  const end = (e: PointerEvent<SVGGElement>, index: number) => {
    const d = press.current;
    if (d === null || d.pointerId !== e.pointerId) return;
    press.current = null;
    if (e.currentTarget.hasPointerCapture(e.pointerId)) {
      e.currentTarget.releasePointerCapture(e.pointerId);
    }
    p.onDragEnd();
    if (e.type === "pointerup" && !d.moved) p.onOpen(index);
  };

  const top = shown.find((h) => h.index === p.selected);
  const topPoint = top && handlePoint(top, s);
  return (
    <g ref={root}>
      {/* biome-ignore lint/a11y/noStaticElementInteractions: pointer shortcut; "Add filter" is the keyboard path */}
      <rect
        x={0}
        y={0}
        width={s.width}
        height={s.height}
        fill="transparent"
        style={{ cursor: p.addRefusal !== null && !p.disabled ? "not-allowed" : undefined }}
        onMouseDown={(e) => e.preventDefault()}
        onClick={() => !p.disabled && p.onClear()}
        onDoubleClick={addAt}
      >
        {p.addRefusal !== null && <title>{p.addRefusal}</title>}
      </rect>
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
            data-band={h.index}
            role="button"
            tabIndex={0}
            aria-label={handleLabel(filter ?? {}, h.index)}
            className="outline-none"
            style={{ touchAction: "none", cursor }}
            onFocus={() => p.onSelect(h.index)}
            onContextMenu={(e) => {
              if (p.disabled) return;
              e.preventDefault();
              p.onSelect(h.index);
              p.onOpen(h.index);
            }}
            onPointerDown={(e) => down(e, h)}
            onPointerMove={(e) => move(e, h)}
            onPointerUp={(e) => end(e, h.index)}
            onPointerCancel={(e) => end(e, h.index)}
            onLostPointerCapture={(e) => end(e, h.index)}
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
