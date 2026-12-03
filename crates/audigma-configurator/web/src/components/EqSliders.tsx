import { RotateCcw } from "lucide-react";
import { type KeyboardEvent, type PointerEvent, useEffect, useId, useRef, useState } from "react";
import type { EqConvertRequest, EqLayout, EqPresetResponse } from "../generated/types";
import { api } from "../lib/client";
import {
  bandLabel,
  bandTag,
  convertToParametric,
  fractionOfGain,
  GRAPHIC_WINDOW_DB,
  type GraphicBandView,
  gainAtFraction,
  graphicBands,
  importedPreset,
  type PresetValue,
  preampText,
  presetCurves,
  type StepSize,
  setBandGain,
  stepBandGain,
  stepSize,
  wheelSteps,
} from "../lib/eq";
import { EqPlot } from "./EqPlot";
import { Btn } from "./Navbar";
import { Alert, Modal, Switch } from "./ui";

const MINUS = "\u2212";
const CURVE_KEY = "audigma-eq-curve";

/** Readout of a band's real gain: signed with a real minus, 1 decimal, 2 when the hundredth is nonzero. */
export function gainText(db: number): string {
  const hundredths = Math.round(Math.abs(db) * 100);
  const mag = (hundredths / 100).toFixed(hundredths % 10 === 0 ? 1 : 2);
  if (hundredths === 0) return mag;
  return db > 0 ? `+${mag}` : `${MINUS}${mag}`;
}

/** Slider name: "63 Hz", "1.53 kHz", "low shelf 80 Hz". */
export function bandName(type: string, freqHz: number): string {
  const label = bandLabel(freqHz);
  const hz = label.endsWith("k") ? `${label.slice(0, -1)} kHz` : `${label} Hz`;
  const kind = type === "low-shelf" ? "low shelf " : type === "high-shelf" ? "high shelf " : "";
  return `${kind}${hz}`;
}

/** The remembered *Show curve* setting; false when unset or without storage. */
export function storedShowCurve(): boolean {
  try {
    return localStorage.getItem(CURVE_KEY) === "1";
  } catch {
    return false;
  }
}

export function storeShowCurve(on: boolean): void {
  try {
    localStorage.setItem(CURVE_KEY, on ? "1" : "0");
  } catch {
    // no storage: the choice lasts for this page only
  }
}

/** Gap in px between slider columns: wider for few bands, none for the 31-band layout. */
export function bankGap(bands: number): number {
  if (bands <= 8) return 24;
  if (bands <= 10) return 16;
  if (bands <= 15) return 4;
  return 0;
}

export interface GraphicalViewProps {
  name: string;
  preset: PresetValue;
  /** null: unknown layout, or the layouts are not loaded yet (`layoutsLoaded` false). */
  layout: EqLayout | null;
  /** Whether the layouts have loaded; default true. */
  layoutsLoaded?: boolean;
  full: EqPresetResponse | null;
  /** Errors under `eq.presets.<name>.filters`. */
  errors: string[];
  locked: boolean;
  /**
   * Writes `f` of the latest accepted preset; `coalesce` merges waiting writes of the same key.
   * Resolves to whether the edit was accepted.
   */
  write: (f: (p: PresetValue) => PresetValue | null, coalesce?: string) => Promise<boolean>;
}

/** One key or wheel step waiting for its write. */
export interface QueuedStep {
  direction: 1 | -1;
  size: StepSize;
}

/**
 * `steps` applied in order to the real gain `gain` through `stepBandGain`, as if each ran on its
 * own: a step that would not move (at the ±12 dB limit) is skipped. null
 * when the gain does not change.
 */
export function applySteps(gain: number, steps: readonly QueuedStep[]): number | null {
  let g = gain;
  for (const s of steps) g = stepBandGain(g, s.direction, s.size) ?? g;
  return g === gain ? null : g;
}

/** The slider bank of a graphical preset (docs/processing/ParametricEq.md §10). */
export function GraphicalView(p: GraphicalViewProps) {
  const { name, layout, full } = p;
  const loaded = p.layoutsLoaded ?? true;
  const bands = layout === null ? null : graphicBands(p.preset, layout);
  const [showCurve, setShowCurve] = useState(storedShowCurve);
  const [confirming, setConfirming] = useState(false);
  const curveId = useId();

  const setBand = (i: number, gain: number, coalesce?: string) => {
    if (layout === null || p.locked) return;
    void p.write(
      (x) => (graphicBands(x, layout) === null ? null : setBandGain(x, layout, i, gain)),
      coalesce,
    );
  };
  // Key and wheel steps wait per band until their write runs; the write applies them to the gain
  // the queue last accepted, so every step lands exactly once whatever the render shows.
  const queued = useRef<QueuedStep[][]>([]);
  const step = (i: number, steps: number, size: StepSize) => {
    if (layout === null || p.locked) return;
    queued.current[i] ??= [];
    const list = queued.current[i];
    const direction = steps > 0 ? 1 : -1;
    for (let n = 0; n < Math.abs(steps); n += 1) list.push({ direction, size });
    void p.write((x) => {
      const drained = list.splice(0);
      const gain = graphicBands(x, layout)?.[i]?.gain_db;
      const next = gain === undefined ? null : applySteps(gain, drained);
      return next === null ? null : setBandGain(x, layout, i, next);
    }, `eq.presets.${name}.band${i}.step`);
  };

  // A preset that maps onto its layout converts on the server (the compensated gains are computed
  // there); a broken one keeps its filters as written.
  const convert = async () => {
    if (bands === null) {
      void p.write((x) => convertToParametric(x, layout));
      return;
    }
    const snapshot = p.preset;
    try {
      const r = await api.eqConvert({ preset: snapshot as unknown as EqConvertRequest["preset"] });
      // The server writes unset keys as null, which a config file cannot hold.
      const converted = importedPreset(r.preset, r.preset.description ?? "");
      void p.write(() => converted);
    } catch {
      // The preset stays as it is; the draft's own error display reports nothing for this call.
    }
  };

  const unknown = layout === null && loaded;
  const explanation =
    layout === null
      ? loaded
        ? `This preset's graphical layout ${String(p.preset.graphical)} is unknown. Convert it to parametric to edit its filters, or fix the file.`
        : "Loading layouts…"
      : bands === null
        ? "This preset's filters do not match its graphical layout. Convert it to parametric to edit them, or fix the file."
        : null;
  const canConvert = layout !== null || unknown;

  return (
    <div className="space-y-3">
      <div className="flex flex-wrap items-center gap-x-3 gap-y-2">
        {full && (
          <span className="text-sm text-muted">
            {preampText(full.response.preamp_db, full.preamp_rate_hz)}
          </span>
        )}
        {bands !== null && (
          <span className="inline-flex items-center gap-2">
            <Switch
              id={curveId}
              checked={showCurve}
              label="Show curve"
              onChange={(on) => {
                setShowCurve(on);
                storeShowCurve(on);
              }}
            />
            <label htmlFor={curveId} className="text-sm">
              Show curve
            </label>
          </span>
        )}
        {canConvert && (
          <span className="ml-auto">
            <Btn disabled={p.locked} onClick={() => setConfirming(true)}>
              Convert to parametric
            </Btn>
          </span>
        )}
      </div>
      {p.errors.map((m) => (
        <Alert key={m} kind="error">
          {m}
        </Alert>
      ))}
      {explanation !== null && <p className="text-sm text-muted">{explanation}</p>}
      {bands !== null && (
        // Outer box scrolls; the inner row is as wide as its columns and centred, so a row wider
        // than the box starts at its left edge instead of being clipped.
        <div className="overflow-x-auto rounded-ant border border-line-soft pt-2 pb-1">
          {/* biome-ignore lint/a11y/useSemanticElements: a fieldset would add a legend and default styling */}
          <div
            role="group"
            aria-label={`Bands of ${name}`}
            className="mx-auto flex w-max"
            style={{ gap: bankGap(bands.length) }}
          >
            {bands.map((b, i) => (
              <BandColumn
                key={`${b.type}/${b.freq_hz}`}
                band={b}
                locked={p.locked}
                onGain={(g) => setBand(i, g, `eq.presets.${name}.band${i}`)}
                onStep={(steps, size) => step(i, steps, size)}
                onReset={() => setBand(i, 0)}
              />
            ))}
          </div>
        </div>
      )}
      {showCurve && full && bands !== null && (
        <EqPlot
          freqs={full.freqs_hz}
          curves={presetCurves(full.response, "all")}
          height={200}
          ariaLabel={`Frequency response of preset ${name}`}
        />
      )}
      {confirming && (
        <Modal title="Convert to parametric" onClose={() => setConfirming(false)}>
          <p className="mb-4">
            The preset becomes the filters that run now: the sections' gains, rounded to 0.01 dB, so
            the sound does not change. It will show the parametric editor and cannot be turned back
            into sliders.
          </p>
          <div className="flex justify-end gap-2">
            <Btn onClick={() => setConfirming(false)}>Cancel</Btn>
            <Btn
              primary
              disabled={p.locked}
              onClick={() => {
                setConfirming(false);
                void convert();
              }}
            >
              Convert
            </Btn>
          </div>
        </Modal>
      )}
    </div>
  );
}

interface BandColumnProps {
  band: GraphicBandView;
  locked: boolean;
  /** A pointer set the gain (coalesced per band). */
  onGain: (gain: number) => void;
  /** `steps` key or wheel steps (sign = direction). */
  onStep: (steps: number, size: StepSize) => void;
  onReset: () => void;
}

function BandColumn(p: BandColumnProps) {
  const { band: b } = p;
  const name = bandName(b.type, b.freq_hz);
  const tag = bandTag(b.type);
  const readout = gainText(b.gain_db);
  return (
    <div className="flex w-8.5 shrink-0 flex-col items-center gap-1 px-0.5">
      <span className="text-xs tabular-nums text-muted">{readout}</span>
      <Slider {...p} name={name} />
      <span className="text-xs leading-4 tabular-nums">{bandLabel(b.freq_hz)}</span>
      {tag && <span className="text-[10px] leading-3 text-muted">{tag}</span>}
      <button
        type="button"
        aria-label={`Reset ${name} to 0 dB`}
        title="Reset to 0 dB"
        disabled={p.locked || b.gain_db === 0}
        onClick={p.onReset}
        className="rounded-sm p-0.5 text-muted hover:text-primary disabled:cursor-not-allowed disabled:opacity-40 disabled:hover:text-muted"
      >
        <RotateCcw size={12} aria-hidden />
      </button>
    </div>
  );
}

const KEY_DIRECTION: Record<string, 1 | -1> = {
  ArrowUp: 1,
  ArrowRight: 1,
  ArrowDown: -1,
  ArrowLeft: -1,
};

/** A pointer press: on the thumb it grabs at `offset` from the thumb's centre and writes only once moved. */
interface Press {
  offset: number;
  startY: number;
  moved: boolean;
}

function Slider(p: BandColumnProps & { name: string }) {
  const { band: b } = p;
  const track = useRef<HTMLDivElement>(null);
  const thumb = useRef<HTMLDivElement>(null);
  const press = useRef<Press | null>(null);
  const lastSent = useRef<number | null>(null);

  const gainAt = (y: number) => {
    const r = track.current?.getBoundingClientRect();
    if (!r || r.height <= 0) return;
    const fraction = Math.min(1, Math.max(0, 1 - (y - r.top) / r.height));
    const g = gainAtFraction(fraction);
    if (g === lastSent.current) return;
    lastSent.current = g;
    p.onGain(g);
  };
  const down = (e: PointerEvent<HTMLDivElement>) => {
    if (p.locked || e.button !== 0) return;
    e.preventDefault();
    e.currentTarget.focus();
    e.currentTarget.setPointerCapture(e.pointerId);
    lastSent.current = null;
    const t = thumb.current;
    if (t !== null && e.target instanceof Node && t.contains(e.target)) {
      const r = t.getBoundingClientRect();
      press.current = {
        offset: e.clientY - (r.top + r.height / 2),
        startY: e.clientY,
        moved: false,
      };
      return;
    }
    press.current = { offset: 0, startY: e.clientY, moved: true };
    gainAt(e.clientY);
  };
  const move = (e: PointerEvent<HTMLDivElement>) => {
    const d = press.current;
    if (p.locked || d === null || !e.currentTarget.hasPointerCapture(e.pointerId)) return;
    if (!d.moved && e.clientY === d.startY) return;
    d.moved = true;
    gainAt(e.clientY - d.offset);
  };
  const release = () => {
    press.current = null;
    lastSent.current = null;
  };
  const key = (e: KeyboardEvent<HTMLDivElement>) => {
    const direction = KEY_DIRECTION[e.key];
    if (p.locked || direction === undefined || e.ctrlKey || e.metaKey) return;
    e.preventDefault();
    p.onStep(direction, stepSize(e));
  };

  const el = useRef<HTMLDivElement>(null);
  const accum = useRef(0);
  const wheelHandler = useRef((_e: WheelEvent) => {});
  wheelHandler.current = (e) => {
    if (p.locked) return;
    e.preventDefault();
    const r = wheelSteps(accum.current, e);
    accum.current = r.accum;
    if (r.steps !== 0) p.onStep(r.steps, stepSize(e));
  };
  useEffect(() => {
    const node = el.current;
    if (!node) return;
    const on = (e: WheelEvent) => wheelHandler.current(e);
    node.addEventListener("wheel", on, { passive: false });
    return () => node.removeEventListener("wheel", on);
  }, []);

  const at = fractionOfGain(b.gain_db) * 100;
  const zero = fractionOfGain(0) * 100;
  return (
    <div
      ref={el}
      role="slider"
      tabIndex={0}
      aria-label={`${p.name} band`}
      aria-orientation="vertical"
      aria-valuemin={-GRAPHIC_WINDOW_DB}
      aria-valuemax={GRAPHIC_WINDOW_DB}
      aria-valuenow={b.gain_db}
      aria-valuetext={`${gainText(b.gain_db)} dB`}
      aria-disabled={p.locked || undefined}
      onPointerDown={down}
      onPointerMove={move}
      onPointerUp={release}
      onPointerCancel={release}
      onKeyDown={key}
      onDoubleClick={() => !p.locked && p.onGain(0)}
      onBlur={() => {
        accum.current = 0;
      }}
      className={`group relative h-40 w-full touch-none rounded-sm outline-none ${
        p.locked ? "cursor-not-allowed opacity-50" : "cursor-pointer"
      }`}
    >
      <div ref={track} className="absolute inset-x-0 top-1.5 bottom-1.5">
        <div className="absolute inset-y-0 left-1/2 w-1 -translate-x-1/2 rounded-full bg-line" />
        <div
          className="absolute left-1/2 h-px w-3 -translate-x-1/2 bg-muted"
          style={{ bottom: `${zero}%` }}
        />
        <div
          className="absolute left-1/2 w-1 -translate-x-1/2 rounded-full bg-primary"
          style={{ bottom: `${Math.min(at, zero)}%`, height: `${Math.abs(at - zero)}%` }}
        />
        <div
          className="absolute left-1/2 h-3 w-5 -translate-x-1/2 translate-y-1/2 rounded-sm bg-primary shadow group-focus-visible:ring-2 group-focus-visible:ring-primary group-focus-visible:ring-offset-1 group-focus-visible:ring-offset-card"
          ref={thumb}
          style={{ bottom: `${at}%` }}
        />
      </div>
    </div>
  );
}
