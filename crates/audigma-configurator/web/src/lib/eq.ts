import type {
  ApoPreamp,
  ConfigValue,
  EqCurrentResponse,
  EqFilterType,
  EqLayout,
  EqLayoutBand,
  EqPreset,
  EqResponse,
} from "../generated/types";
import type { Values } from "./catalog";

/** Okabe-Ito, by position order in input.channel_positions; cycles past six. */
export const EQ_PALETTE: readonly string[] = [
  "#0072B2",
  "#D55E00",
  "#009E73",
  "#E69F00",
  "#CC79A7",
  "#56B4E9",
];

export function channelColor(index: number): string {
  return EQ_PALETTE[index % EQ_PALETTE.length] as string;
}

// ---- preset names and slots -----------------------------------------------------------------

export const PRESET_NAME_MAX = 32;

/** null when valid; else a short reason. */
export function presetNameProblem(name: string, taken: readonly string[]): string | null {
  if (name === "") return "Enter a name.";
  if (name.length > PRESET_NAME_MAX) return `At most ${PRESET_NAME_MAX} characters.`;
  if (!/^[A-Za-z0-9_-]+$/.test(name)) return "Use letters, digits, _ and - only.";
  if (name === "off") return "“off” is reserved.";
  if (taken.includes(name)) return "That name is taken.";
  return null;
}

/** `base` if free, else `base-2`, `base-3`, ...; at most 32 chars (the base is trimmed, not the suffix). */
export function uniqueName(base: string, taken: readonly string[]): string {
  const trimmed = base.slice(0, PRESET_NAME_MAX);
  if (!taken.includes(trimmed)) return trimmed;
  for (let n = 2; ; n++) {
    const suffix = `-${n}`;
    const name = base.slice(0, PRESET_NAME_MAX - suffix.length) + suffix;
    if (!taken.includes(name)) return name;
  }
}

/** A slot's value as a preset name, or null for unset / "off". */
export function slotPreset(v: ConfigValue | undefined): string | null {
  return typeof v === "string" && v !== "" && v !== "off" ? v : null;
}

/** Preset names of `set["eq.presets"]`, sorted. */
export function presetNames(set: Values): string[] {
  const t = set["eq.presets"];
  if (typeof t !== "object" || t === null || Array.isArray(t)) return [];
  return Object.keys(t).sort((a, b) => a.localeCompare(b));
}

export type EqSlot = "primary" | "overlay";

export interface SlotChip {
  slot: EqSlot;
  preset: string | null;
  missing: boolean;
  duplicate: boolean;
  active: boolean;
  disabled: boolean;
}

/** [primary, overlay]. */
export function slotChips(set: Values, selected: string | null): [SlotChip, SlotChip] {
  const names = presetNames(set);
  const primary = slotPreset(set["eq.primary"]);
  const chip = (slot: EqSlot): SlotChip => {
    const preset = slotPreset(set[`eq.${slot}`]);
    const missing = preset !== null && !names.includes(preset);
    return {
      slot,
      preset,
      missing,
      duplicate: slot === "overlay" && preset !== null && preset === primary,
      active: preset !== null && preset === selected,
      disabled: preset === null || missing,
    };
  };
  return [chip("primary"), chip("overlay")];
}

/** The "Set as" toggle in the preset editor. */
export interface SetAsButton {
  slot: EqSlot;
  pressed: boolean;
  disabled: string | null;
  edit: Values;
}

export function setAsButtons(set: Values, name: string): [SetAsButton, SetAsButton] {
  const primaryNamed = slotPreset(set["eq.primary"]) === name;
  const button = (slot: EqSlot): SetAsButton => {
    const pressed = slotPreset(set[`eq.${slot}`]) === name;
    return {
      slot,
      pressed,
      disabled: slot === "overlay" && primaryNamed && !pressed ? "already primary" : null,
      edit: { [`eq.${slot}`]: pressed ? "off" : name },
    };
  };
  return [button("primary"), button("overlay")];
}

/** One batched rename; throws if `from` is absent. */
export function renameEdit(
  set: Values,
  from: string,
  to: string,
): { set: Values; unset: string[] } {
  const table = set["eq.presets"];
  if (typeof table !== "object" || table === null || Array.isArray(table) || !(from in table))
    throw new Error(`no preset named ${from}`);
  const out: Values = { [`eq.presets.${to}`]: table[from] as ConfigValue };
  for (const slot of ["primary", "overlay"] as const)
    if (slotPreset(set[`eq.${slot}`]) === from) out[`eq.${slot}`] = to;
  return { set: out, unset: [`eq.presets.${from}`] };
}

// ---- issue paths ----------------------------------------------------------------------------

const isUnder = (path: string, prefix: string) =>
  path === prefix || path.startsWith(`${prefix}.`) || path.startsWith(`${prefix}[`);

/** Issues at `prefix` or below it. */
export function under<T extends { path: string | null }>(items: readonly T[], prefix: string): T[] {
  return items.filter((i) => i.path !== null && isUnder(i.path, prefix));
}

/** The same for a Record<path, message>. */
export function errorsUnder(errors: Record<string, string>, prefix: string): [string, string][] {
  return Object.entries(errors).filter(([p]) => isUnder(p, prefix));
}

// ---- curves ---------------------------------------------------------------------------------

export type ChannelView = "all" | string;
export type CurveStyle = "solid" | "dashed" | "dotted";

export interface Curve {
  key: string;
  part: "preset" | "primary" | "overlay" | "combined";
  position: string | null;
  color: string;
  style: CurveStyle;
  magnitudeDb: number[];
}

/** Color of a position: channelColor(first index of the position in `positions`); 0 if absent. */
export function positionColor(positions: readonly string[], position: string): string {
  return channelColor(Math.max(0, positions.indexOf(position)));
}

/** Positions of a response in order, duplicates removed. */
export function positionsOf(r: EqResponse): string[] {
  return [...new Set(r.channels.map((c) => c.position))];
}

type Part = Curve["part"];

function curve(
  part: Part,
  position: string | null,
  color: string,
  style: CurveStyle,
  magnitudeDb: number[],
): Curve {
  return { key: `${part}:${position ?? "all"}`, part, position, color, style, magnitudeDb };
}

/** One solid curve per distinct position, colored by position. */
function perChannel(part: Part, r: EqResponse): Curve[] {
  const positions = positionsOf(r);
  return positions.flatMap((p) => {
    const c = r.channels.find((x) => x.position === p);
    return c ? [curve(part, p, positionColor(positions, p), "solid", c.magnitude_db)] : [];
  });
}

export function presetCurves(r: EqResponse, view: ChannelView): Curve[] {
  if (view === "all") {
    if (!r.uniform) return perChannel("preset", r);
    const c = r.channels[0];
    return c ? [curve("preset", null, channelColor(0), "solid", c.magnitude_db)] : [];
  }
  const c = r.channels.find((x) => x.position === view);
  return c
    ? [curve("preset", view, positionColor(positionsOf(r), view), "solid", c.magnitude_db)]
    : [];
}

export function previewCurves(c: EqCurrentResponse, view: ChannelView): Curve[] {
  const combined = c.combined;
  if (combined === null) return [];
  const parts: [Part, CurveStyle, EqResponse | null][] = [
    ["primary", "dashed", c.primary?.response ?? null],
    ["overlay", "dotted", c.overlay?.response ?? null],
    ["combined", "solid", combined],
  ];
  if (view === "all") {
    const specific = [c.primary, c.overlay].some((p) => p !== null && !p.response.uniform);
    if (specific) return perChannel("combined", combined);
    return parts.flatMap(([part, style, r]) => {
      const ch = r?.channels[0];
      return ch ? [curve(part, null, channelColor(0), style, ch.magnitude_db)] : [];
    });
  }
  const color = positionColor(positionsOf(combined), view);
  return parts.flatMap(([part, style, r]) => {
    const ch = r?.channels.find((x) => x.position === view);
    return ch ? [curve(part, view, color, style, ch.magnitude_db)] : [];
  });
}

// ---- plot axes ------------------------------------------------------------------------------

export const EQ_FREQ_MIN = 10;
export const EQ_FREQ_MAX = 20000;
export const FREQ_TICKS = [20, 50, 100, 200, 500, 1000, 2000, 5000, 10000, 20000];

const LOG_SPAN = Math.log(EQ_FREQ_MAX / EQ_FREQ_MIN);

/** Log mapping of [EQ_FREQ_MIN, EQ_FREQ_MAX] onto [0, width]. */
export function xOfFreq(f: number, width: number): number {
  return (width * Math.log(f / EQ_FREQ_MIN)) / LOG_SPAN;
}

/** Inverse of xOfFreq, clamped to the range. */
export function freqOfX(x: number, width: number): number {
  const t = Math.min(1, Math.max(0, x / width));
  return EQ_FREQ_MIN * Math.exp(t * LOG_SPAN);
}

const DB_STEP = 6;

/** Default [-12, 12], widened in 6 dB steps to keep the curves 1 dB inside (cap +24 / -36). */
export function dbRange(curves: readonly { magnitudeDb: readonly number[] }[]): [number, number] {
  let max = Number.NEGATIVE_INFINITY;
  let min = Number.POSITIVE_INFINITY;
  for (const c of curves)
    for (const v of c.magnitudeDb) {
      if (v > max) max = v;
      if (v < min) min = v;
    }
  let hi = 12;
  let lo = -12;
  if (max + 1 > hi) hi = Math.min(24, hi + Math.ceil((max + 1 - hi) / DB_STEP) * DB_STEP);
  if (min - 1 < lo) lo = Math.max(-36, lo - Math.ceil((lo - min + 1) / DB_STEP) * DB_STEP);
  return [lo, hi];
}

/** Linear: hi → 0, lo → height. */
export function yOfDb(db: number, lo: number, hi: number, height: number): number {
  return ((hi - db) / (hi - lo)) * height;
}

export function dbOfY(y: number, lo: number, hi: number, height: number): number {
  return hi - (y / height) * (hi - lo);
}

/** Plot widths (px) below which only the labels in `SPARSE_LABELS` are drawn. */
export const SPARSE_LABEL_WIDTH = 320;
const SPARSE_LABELS = [20, 100, 1000, 10000];

/** Whether the label of tick `f` is drawn on a plot area `width` px wide (ten labels collide when it is narrow). */
export function freqLabelShown(f: number, width: number): boolean {
  return width >= SPARSE_LABEL_WIDTH || SPARSE_LABELS.includes(f);
}

/** Tick labels: 20, 50, ..., "1k", "2k", ..., "20k". */
export function freqLabel(f: number): string {
  return f >= 1000 ? `${f / 1000}k` : String(f);
}

export interface LegendEntry {
  key: string;
  label: string;
  color: string;
  style: CurveStyle;
}

/** SVG path `d` through the points; coordinates rounded to 0.1 px, a non-finite point starts a new subpath. */
export function curvePath(
  freqs: readonly number[],
  magnitudeDb: readonly number[],
  s: { x: (f: number) => number; y: (db: number) => number },
): string {
  const round = (v: number) => Math.round(v * 10) / 10;
  let d = "";
  let pen = false;
  for (let i = 0; i < freqs.length; i++) {
    const x = s.x(freqs[i] as number);
    const y = s.y(magnitudeDb[i] as number);
    if (!Number.isFinite(x) || !Number.isFinite(y)) {
      pen = false;
      continue;
    }
    d += `${pen ? "L" : "M"}${round(x)},${round(y)}`;
    pen = true;
  }
  return d;
}

/** Every 6 dB from `lo` to `hi` inclusive. */
export function dbTicks(lo: number, hi: number): number[] {
  const ticks: number[] = [];
  for (let v = lo; v <= hi; v += DB_STEP) ticks.push(v);
  return ticks;
}

/** "auto-preamp −3.5 dB at 384 kHz" (U+2212 minus; "0.0 dB" for 0 and -0). */
export function preampText(db: number, rateHz: number): string {
  const mag = Math.abs(db).toFixed(1);
  const value = mag === "0.0" || db >= 0 ? mag : `\u2212${mag}`;
  return `auto-preamp ${value} dB at ${rateHz / 1000} kHz`;
}

/** Legend entries matching `previewCurves(c, view)`. */
export function previewLegend(c: EqCurrentResponse, view: ChannelView): LegendEntry[] {
  const combined = c.combined;
  if (combined === null) return [];
  const names: Record<Part, string> = {
    preset: "",
    primary: `primary ${c.primary?.preset ?? ""}`,
    overlay: `overlay ${c.overlay?.preset ?? ""}`,
    combined: "combined",
  };
  return previewCurves(c, view).map((x) => ({
    key: x.key,
    label: view === "all" && x.position !== null ? x.position : names[x.part],
    color: x.color,
    style: x.style,
  }));
}

/** `view`, or "all" if that position is gone. */
export function fallbackView(view: ChannelView, positions: readonly string[]): ChannelView {
  return view === "all" || positions.includes(view) ? view : "all";
}

// ---- preset editing -------------------------------------------------------------------------

/** Filter types (docs/processing/ParametricEq.md §2). */
export const FILTER_TYPES = [
  "peaking",
  "low-shelf",
  "high-shelf",
  "low-pass",
  "high-pass",
  "notch",
  "all-pass",
] as const;
export const MAX_FILTERS = 32;

/** Short button labels of the filter types, same order as `FILTER_TYPES`. */
export const FILTER_TYPE_SHORT: Record<(typeof FILTER_TYPES)[number], string> = {
  peaking: "P",
  "low-shelf": "LS",
  "high-shelf": "HS",
  "low-pass": "LP",
  "high-pass": "HP",
  notch: "N",
  "all-pass": "AP",
};

/** A filter as stored: unknown keys survive every edit. */
export type FilterValue = { [key: string]: ConfigValue };
export interface PresetValue {
  description: string | null;
  /** The graphical layout (`4`, `"10_winamp"`, ...); absent for a parametric preset. */
  graphical?: number | string;
  filters: FilterValue[];
}
export type NumberField = "freq_hz" | "gain_db" | "q";

const isTable = (v: unknown): v is { [key: string]: ConfigValue } =>
  typeof v === "object" && v !== null && !Array.isArray(v);

/** The preset `name` of `set["eq.presets"]`, tolerant of junk. */
export function presetValue(set: Values, name: string): PresetValue {
  const table = set["eq.presets"];
  const p = isTable(table) ? table[name] : undefined;
  if (!isTable(p)) return { description: null, filters: [] };
  const filters = Array.isArray(p.filters) ? p.filters.filter(isTable) : [];
  const out: PresetValue = {
    description: typeof p.description === "string" ? p.description : null,
    filters: filters as FilterValue[],
  };
  if (typeof p.graphical === "number" || typeof p.graphical === "string") {
    out.graphical = p.graphical;
  }
  return out;
}

/** The table to send for `eq.presets.<name>`: no `description` when null or empty. */
export function presetTable(p: PresetValue): ConfigValue {
  const out: { [key: string]: ConfigValue } = {};
  if (p.description !== null && p.description !== "") out.description = p.description;
  if (p.graphical !== undefined) out.graphical = p.graphical;
  out.filters = p.filters;
  return out;
}

/** An imported preset as stored: only the keys that are set; description on one line, "" is null. */
export function importedPreset(preset: EqPreset, description: string): PresetValue {
  const filters = (preset.filters ?? []).map((f): FilterValue => {
    const out: FilterValue = { type: f.type, freq_hz: f.freq_hz };
    if (f.gain_db !== null && f.gain_db !== undefined) out.gain_db = f.gain_db;
    if (f.q !== null && f.q !== undefined) out.q = f.q;
    if (f.channels !== null && f.channels !== undefined) out.channels = f.channels;
    return out;
  });
  const text = description.replace(/\r\n|\r|\n/g, " ").trim();
  return { description: text === "" ? null : text, filters };
}

/** The name check for an import (syntax, length, `off`) and whether it replaces an existing preset. */
export function importTarget(
  name: string,
  taken: readonly string[],
): { problem: string | null; replace: boolean } {
  const problem = presetNameProblem(name, []);
  return { problem, replace: problem === null && taken.includes(name) };
}

/** The preamp lines of an import as one phrase ("\u22126.1 dB"), or null when there are none. */
export function preampNote(preamps: readonly ApoPreamp[]): string | null {
  if (preamps.length === 0) return null;
  return preamps
    .map((a) => {
      const mag = Number(Math.abs(a.gain_db).toFixed(2));
      const value = mag === 0 || a.gain_db > 0 ? `${mag}` : `\u2212${mag}`;
      const on = a.channels !== null && a.channels.length > 0 ? ` on ${a.channels.join("+")}` : "";
      return `${value} dB${on}`;
    })
    .join(", ");
}

/** "Line 3: message". */
export function lineText(e: { line: number; message: string }): string {
  return `Line ${e.line}: ${e.message}`;
}

/** Whether the type takes `gain_db`. */
export function hasGain(type: ConfigValue | undefined): boolean {
  return type === "peaking" || type === "low-shelf" || type === "high-shelf";
}

export function setDescription(p: PresetValue, text: string): PresetValue {
  return { ...p, description: text === "" ? null : text };
}

function mapFilter(p: PresetValue, i: number, f: (x: FilterValue) => FilterValue): PresetValue {
  return { ...p, filters: p.filters.map((x, j) => (j === i ? f({ ...x }) : x)) };
}

/** `null` removes the key. */
export function setFilterNumber(
  p: PresetValue,
  i: number,
  field: NumberField,
  value: number | null,
): PresetValue {
  return mapFilter(p, i, (f) => {
    if (value === null) delete f[field];
    else f[field] = value;
    return f;
  });
}

export function setFilterType(p: PresetValue, i: number, type: string): PresetValue {
  return mapFilter(p, i, (f) => {
    f.type = type;
    if (!hasGain(type)) delete f.gain_db;
    else if (f.gain_db === undefined || f.gain_db === null) f.gain_db = 0;
    return f;
  });
}

/** `null` = all channels (removes the key). */
export function setFilterChannels(
  p: PresetValue,
  i: number,
  channels: string[] | null,
): PresetValue {
  return mapFilter(p, i, (f) => {
    if (channels === null) delete f.channels;
    else f.channels = channels;
    return f;
  });
}

export interface ChannelToggle {
  position: string;
  checked: boolean;
  /** The preset after a click. */
  next: PresetValue;
}
export interface ChannelsView {
  all: boolean;
  toggles: ChannelToggle[];
  /** Tokens in the filter that are not in `positions`, in stored order. */
  unknown: string[];
}

function tokens(p: PresetValue, i: number): string[] | null {
  const c = p.filters[i]?.channels;
  return Array.isArray(c) ? c.filter((x): x is string => typeof x === "string") : null;
}

/**
 * The channel buttons of filter `i`. A button is checked when the filter applies to that position
 * (all of them while the key is absent). Clicking from "all" selects that position alone; clicking
 * an unchecked position adds it; clicking a checked one removes it. The key is dropped (all) when
 * the result covers every position and holds no unknown token, or when no known position is left.
 * Unknown tokens survive clicks that leave a known position selected and are otherwise removed only
 * through `removeChannelToken`; emptying the known positions drops the key, unknown tokens included.
 */
export function channelsView(
  p: PresetValue,
  i: number,
  positions: readonly string[],
): ChannelsView {
  const list = tokens(p, i);
  const unknown = (list ?? []).filter((t) => !positions.includes(t));
  const known = (list ?? []).filter((t) => positions.includes(t));
  const toggles = positions.map((position): ChannelToggle => {
    const checked = list === null || known.includes(position);
    let set: string[];
    if (list === null) set = [position];
    else if (checked) set = positions.filter((x) => known.includes(x) && x !== position);
    else set = positions.filter((x) => known.includes(x) || x === position);
    const all = set.length === 0 || (set.length === positions.length && unknown.length === 0);
    return {
      position,
      checked,
      next: setFilterChannels(p, i, all ? null : [...set, ...unknown]),
    };
  });
  return { all: list === null, toggles, unknown };
}

/** Removes one unknown token; an emptied list becomes "all" (absent). */
export function removeChannelToken(p: PresetValue, i: number, token: string): PresetValue {
  const list = tokens(p, i);
  if (list === null) return p;
  const rest = list.filter((t) => t !== token);
  return setFilterChannels(p, i, rest.length === 0 ? null : rest);
}

export function addFilterRefusal(p: PresetValue): string | null {
  return p.filters.length >= MAX_FILTERS ? `at most ${MAX_FILTERS} filters per preset` : null;
}

/** The preset with a new filter, or the reason it is refused. */
export function addFilter(p: PresetValue): { next: PresetValue } | { refused: string } {
  const refused = addFilterRefusal(p);
  if (refused) return { refused };
  const f: FilterValue = { type: "peaking", freq_hz: 1000, gain_db: 0 };
  return { next: { ...p, filters: [...p.filters, f] } };
}

export function removeFilter(p: PresetValue, i: number): PresetValue {
  return { ...p, filters: p.filters.filter((_, j) => j !== i) };
}

// ---- stepping -------------------------------------------------------------------------------

export type StepSize = "fine" | "normal" | "coarse";

/** Alt = fine, Shift = coarse, both or neither = normal. */
export function stepSize(mods: { altKey: boolean; shiftKey: boolean }): StepSize {
  if (mods.altKey === mods.shiftKey) return "normal";
  return mods.altKey ? "fine" : "coarse";
}

const LIMITS: Record<NumberField, [number, number]> = {
  freq_hz: [10, 20000],
  gain_db: [-30, 20],
  q: [0.1, 20],
};
const SIGNIFICANT: Record<"freq_hz" | "q", number> = { freq_hz: 4, q: 3 };
const START: Record<NumberField, number> = { freq_hz: 1000, gain_db: 0, q: Math.SQRT1_2 };
/** Gain steps in dB; freq and Q steps as octave fractions. */
const STEP: Record<NumberField, Record<StepSize, number>> = {
  freq_hz: { fine: 1 / 96, normal: 1 / 24, coarse: 1 / 3 },
  gain_db: { fine: 0.01, normal: 0.1, coarse: 1 },
  q: { fine: 1 / 48, normal: 1 / 12, coarse: 1 / 3 },
};

/** Rounds to the field's precision: freq 4 significant digits, gain 0.01 dB, Q 3 significant digits. */
export function roundValue(field: NumberField, v: number): number {
  const r =
    field === "gain_db" ? Math.round(v * 100) / 100 : Number(v.toPrecision(SIGNIFICANT[field]));
  return r + 0;
}

/** Clamps to freq 10..20000 Hz, gain −30..+20 dB, Q 0.1..20. */
export function clampValue(field: NumberField, v: number): number {
  const [lo, hi] = LIMITS[field];
  return Math.min(hi, Math.max(lo, v));
}

/** One unit of the last kept digit of `v`, looking in `direction` (below a power of ten the digits shrink). */
function lastDigit(field: NumberField, v: number, direction: 1 | -1): number {
  if (field === "gain_db") return 0.01;
  const edge = direction === 1 ? v : v * (1 - 1e-9);
  return 10 ** (Math.floor(Math.log10(edge)) - (SIGNIFICANT[field] - 1));
}

/**
 * One step from `value` (null = absent: freq 1000, gain 0, Q 1/√2), rounded then clamped; moves
 * by one unit of the last kept digit when rounding would not move it. At a limit a step
 * outward returns `value` unchanged.
 */
export function stepValue(
  field: NumberField,
  value: number | null,
  direction: 1 | -1,
  size: StepSize,
): number {
  const start = value ?? START[field];
  const by = STEP[field][size];
  const raw = field === "gain_db" ? start + direction * by : start * 2 ** (direction * by);
  const result = clampValue(field, roundValue(field, raw));
  if (result !== start) return result;
  const nudged = start + direction * lastDigit(field, start, direction);
  return clampValue(field, roundValue(field, nudged));
}

/** Pixels of wheel travel per step in pixel mode. */
export const WHEEL_PIXELS_PER_STEP = 50;

/**
 * Wheel event → whole steps (positive = increase = wheel up). Uses `deltaY`, else `deltaX`.
 * Line/page mode: one step per event. Pixel mode: accumulates and keeps the remainder.
 */
export function wheelSteps(
  accum: number,
  e: { deltaX: number; deltaY: number; deltaMode: number },
): { steps: number; accum: number } {
  const delta = e.deltaY !== 0 ? e.deltaY : e.deltaX;
  if (e.deltaMode !== 0) return { steps: delta < 0 ? 1 : delta > 0 ? -1 : 0, accum };
  const total = accum - delta;
  const steps = Math.trunc(total / WHEEL_PIXELS_PER_STEP) + 0;
  return { steps, accum: total - steps * WHEEL_PIXELS_PER_STEP + 0 };
}

/** "" → null (remove), a finite number → itself, else an error message. */
export function parseNumberText(text: string): { value: number | null } | { error: string } {
  const t = text.trim();
  if (t === "") return { value: null };
  const n = Number(t);
  return Number.isFinite(n) ? { value: n } : { error: "Enter a number" };
}

export function deleteBlocker(set: Values, name: string): string | null {
  const p = slotPreset(set["eq.primary"]) === name;
  const o = slotPreset(set["eq.overlay"]) === name;
  if (p && o) return "in use as primary and overlay";
  return p ? "in use as primary" : o ? "in use as overlay" : null;
}

export function pickSelection(set: Values, current: string | null): string | null {
  const names = presetNames(set);
  if (current !== null && names.includes(current)) return current;
  for (const slot of ["primary", "overlay"] as const) {
    const n = slotPreset(set[`eq.${slot}`]);
    if (n !== null && names.includes(n)) return n;
  }
  return names[0] ?? null;
}

// ---- edit ordering --------------------------------------------------------------------------

export interface DraftEdit {
  set: Values;
  unset: string[];
}

const PRESET_PREFIX = "eq.presets.";

/** `set` with an edit applied the way the server applies it (`eq.presets.<name>` writes into the table). */
export function applyDraftEdit(set: Values, edit: DraftEdit): Values {
  const out: Values = { ...set };
  const raw = out["eq.presets"];
  const table: { [key: string]: ConfigValue } = isTable(raw) ? { ...raw } : {};
  const write = (path: string, v: ConfigValue | undefined) => {
    if (path.startsWith(PRESET_PREFIX)) {
      const name = path.slice(PRESET_PREFIX.length);
      if (v === undefined) delete table[name];
      else table[name] = v;
      out["eq.presets"] = table;
    } else if (v === undefined) delete out[path];
    else out[path] = v;
  };
  for (const p of edit.unset) write(p, undefined);
  for (const [p, v] of Object.entries(edit.set)) write(p, v);
  return out;
}

export interface EditQueue {
  /**
   * Runs `build` after every earlier task settled. `build` receives the draft as the last
   * render holds it with the edits this queue got accepted (since `rendered` last ran idle)
   * applied on top, and returns the edit to send or null to send nothing. Resolves to
   * whether an edit was sent and accepted. A task with `coalesce` that is still waiting is
   * replaced by a newer task with the same key (the replaced promise resolves with the newer
   * task's result, the newer task takes the waiting task's place in line); a running task
   * is never replaced.
   */
  run(build: (base: Values) => DraftEdit | null, opts?: { coalesce?: string }): Promise<boolean>;
  /** The render now holds the accepted edits: forget them, unless a task is running or queued. */
  rendered(): void;
}

/**
 * `send` resolves false when the edit was refused; `current` reads the latest draft values.
 * Accepted edits stay applied after a drain because the render that shows them may come later;
 * edits are absolute, so applying them over a render that already has them changes nothing.
 */
export function createEditQueue(
  send: (set: Values, unset: string[]) => Promise<boolean>,
  current: () => Values,
): EditQueue {
  let tail: Promise<unknown> = Promise.resolve();
  let pending = 0;
  let accepted: DraftEdit[] = [];
  /** Keyed tasks that have not started: the newest `build` and the promise every caller shares. */
  const waiting = new Map<
    string,
    { build: (base: Values) => DraftEdit | null; task: Promise<boolean> }
  >();
  const execute = async (build: (base: Values) => DraftEdit | null) => {
    try {
      const base = accepted.reduce(applyDraftEdit, current());
      const edit = build(base);
      if (edit === null) return false;
      const ok = await send(edit.set, edit.unset);
      if (ok) accepted.push(edit);
      return ok;
    } finally {
      pending -= 1;
    }
  };
  return {
    run(build, opts) {
      const key = opts?.coalesce;
      const queued = key === undefined ? undefined : waiting.get(key);
      if (queued) {
        queued.build = build;
        return queued.task;
      }
      pending += 1;
      const entry = { build, task: Promise.resolve(false) };
      entry.task = tail.then(() => {
        if (key !== undefined) waiting.delete(key);
        return execute(entry.build);
      });
      if (key !== undefined) waiting.set(key, entry);
      tail = entry.task.catch(() => undefined);
      return entry.task;
    },
    rendered() {
      if (pending === 0) accepted = [];
    },
  };
}

// ---- plot handles ---------------------------------------------------------------------------

/** Screen px a press may move and still count as a click. */
export const HANDLE_CLICK_PX = 3;

/** True when a press moved less than HANDLE_CLICK_PX (Euclidean). */
export function isClick(dx: number, dy: number): boolean {
  return Math.hypot(dx, dy) < HANDLE_CLICK_PX;
}

const isFiniteNumber = (v: unknown): v is number => typeof v === "number" && Number.isFinite(v);

/** A draggable band handle on the plot. */
export interface BandHandle {
  /** Filter index in the preset. */
  index: number;
  /** Hz, the filter's value (not clamped). */
  freq: number;
  /** dB (0 for types without gain). */
  db: number;
  /** `null` = neutral. */
  color: string | null;
  /** Skipped by the server. */
  hollow: boolean;
  /** Vertical drag allowed. */
  gain: boolean;
}

/** Visible handles of `p` in `view`, in filter order. */
export function bandHandles(
  p: PresetValue,
  view: ChannelView,
  positions: readonly string[],
  skipped: ReadonlySet<number>,
): BandHandle[] {
  const out: BandHandle[] = [];
  p.filters.forEach((f, index) => {
    if (!isFiniteNumber(f.freq_hz)) return;
    const channels = Array.isArray(f.channels) ? f.channels : null;
    if (view !== "all" && channels !== null && !channels.some((c) => c === view)) return;
    const token = channels !== null && channels.length === 1 ? channels[0] : undefined;
    const gain = hasGain(f.type);
    out.push({
      index,
      freq: f.freq_hz,
      db: gain && isFiniteNumber(f.gain_db) ? f.gain_db : 0,
      color:
        typeof token === "string" && positions.includes(token)
          ? positionColor(positions, token)
          : null,
      hollow: skipped.has(index),
      gain,
    });
  });
  return out;
}

/** Filter indexes in `skipped` paths of preset `name` (`eq.presets.<name>.filters[N]`); others ignored. */
export function skippedIndexes(skipped: readonly string[], name: string): Set<number> {
  const head = `eq.presets.${name}.filters[`;
  const out = new Set<number>();
  for (const path of skipped) {
    if (!path.startsWith(head) || !path.endsWith("]")) continue;
    const digits = path.slice(head.length, -1);
    if (/^\d+$/.test(digits)) out.add(Number(digits));
  }
  return out;
}

/** Plot scales as the handle helpers need them (plot-area px). */
interface HandleScales {
  x(f: number): number;
  y(db: number): number;
  width: number;
  height: number;
}

/** Handle centre in plot-area px, clamped onto [0, width] × [0, height]. */
export function handlePoint(
  h: { freq: number; db: number },
  s: HandleScales,
): { x: number; y: number } {
  const edge = (v: number, max: number) => Math.min(max, Math.max(0, v));
  return {
    x: edge(s.x(clampValue("freq_hz", h.freq)), s.width),
    y: edge(s.y(h.db), s.height),
  };
}

/** Values for a drag: pointer and offset in plot-area px. Gain omitted when `gain` is false. */
export function dragValues(
  pointer: { x: number; y: number },
  offset: { dx: number; dy: number },
  gain: boolean,
  s: { freq(x: number): number; db(y: number): number },
): { freq_hz: number; gain_db?: number } {
  const freq_hz = roundValue("freq_hz", clampValue("freq_hz", s.freq(pointer.x - offset.dx)));
  if (!gain) return { freq_hz };
  const gain_db = roundValue("gain_db", clampValue("gain_db", s.db(pointer.y - offset.dy)));
  return { freq_hz, gain_db };
}

/** Number fields written for one band and not yet shown by the draft. */
export type BandValues = Partial<Record<NumberField, number>>;

/** `f` with the values written but not yet shown by the draft laid over it: the start of the next step. */
export function withValues(f: FilterValue, values: BandValues | null): FilterValue {
  return values === null ? f : { ...f, ...values };
}

/** Sets several number fields of filter `i` at once (one write). */
export function setFilterValues(
  p: PresetValue,
  i: number,
  values: Partial<Record<NumberField, number>>,
): PresetValue {
  return mapFilter(p, i, (f) => Object.assign(f, values));
}

/** Adds a peaking band at (freq, db) for `view`; returns the new index. */
export function addFilterAt(
  p: PresetValue,
  freq: number,
  db: number,
  view: ChannelView,
): { next: PresetValue; index: number } | { refused: string } {
  const refused = addFilterRefusal(p);
  if (refused) return { refused };
  const f: FilterValue = {
    type: "peaking",
    freq_hz: roundValue("freq_hz", clampValue("freq_hz", freq)),
    gain_db: roundValue("gain_db", clampValue("gain_db", db)),
    q: roundValue("q", Math.SQRT1_2),
  };
  if (view !== "all") f.channels = [view];
  return { next: { ...p, filters: [...p.filters, f] }, index: p.filters.length };
}

/** Arrow-key nudge of filter `f`, or null when the key does not apply. */
export function nudge(
  f: FilterValue,
  key: string,
  mods: { altKey: boolean; shiftKey: boolean },
): { field: NumberField; value: number } | null {
  const size = stepSize(mods);
  const current = (field: NumberField) => (isFiniteNumber(f[field]) ? f[field] : null);
  switch (key) {
    case "ArrowLeft":
    case "ArrowRight":
      return {
        field: "freq_hz",
        value: stepValue("freq_hz", current("freq_hz"), key === "ArrowRight" ? 1 : -1, size),
      };
    case "ArrowUp":
    case "ArrowDown":
      if (!hasGain(f.type)) return null;
      return {
        field: "gain_db",
        value: stepValue("gain_db", current("gain_db"), key === "ArrowUp" ? 1 : -1, size),
      };
    default:
      return null;
  }
}

/** True for text-entry targets where Delete and arrows must keep their editing meaning. */
export function isTypingTarget(
  el: { tagName: string; isContentEditable?: boolean } | null,
): boolean {
  if (el === null) return false;
  return (
    el.tagName === "INPUT" ||
    el.tagName === "TEXTAREA" ||
    el.tagName === "SELECT" ||
    el.isContentEditable === true
  );
}

/** The popover's width: its natural one, but never wider than the plot area. */
export function popoverWidth(natural: number, boxWidth: number): number {
  return Math.max(0, Math.min(natural, boxWidth));
}

/** Popover top-left in box px. */
export function popoverPlacement(
  anchor: { x: number; y: number },
  size: { w: number; h: number },
  box: { w: number; h: number },
  gap: number,
): { left: number; top: number } {
  const fit = (v: number, extent: number, limit: number) =>
    Math.max(0, Math.min(v, limit - extent));
  const right = anchor.x + gap;
  const left = anchor.x - gap - size.w;
  const preferred =
    right + size.w <= box.w ? right : left >= 0 ? left : Math.min(right, box.w - size.w);
  return {
    left: fit(preferred, size.w, box.w),
    top: fit(anchor.y - size.h / 2, size.h, box.h),
  };
}

/** Accessible handle label, e.g. "Band 3: peaking, 1000 Hz, +3 dB, Q 0.707" (1-based; parts absent when the value is). */
export function handleLabel(f: FilterValue, index: number): string {
  const parts: string[] = [];
  if (typeof f.type === "string") parts.push(f.type);
  if (isFiniteNumber(f.freq_hz)) parts.push(`${f.freq_hz} Hz`);
  if (hasGain(f.type) && isFiniteNumber(f.gain_db)) {
    const g = f.gain_db;
    parts.push(`${g >= 0 ? "+" : "\u2212"}${Math.abs(g)} dB`);
  }
  if (isFiniteNumber(f.q)) parts.push(`Q ${f.q}`);
  return `Band ${index + 1}: ${parts.join(", ")}`;
}

// ---- graphical presets (docs/processing/ParametricEq.md §10) -------------------------------

/** Slider window in dB either side of 0; the config limit stays −30..+20 dB. */
export const GRAPHIC_WINDOW_DB = 12;

/** Clamps to ±GRAPHIC_WINDOW_DB. */
function windowed(db: number): number {
  return Math.min(GRAPHIC_WINDOW_DB, Math.max(-GRAPHIC_WINDOW_DB, db));
}

/** Whether filter `f` names band `b`: type and freq_hz exactly the band's. */
function onBand(f: FilterValue, b: EqLayoutBand): boolean {
  return f.type === b.type && f.freq_hz === b.freq_hz;
}

/** The layout of `graphical` (`5`, `"5"`, `"10_winamp"`): name === String(graphical); null if none or unknown. */
export function layoutOf(
  layouts: readonly EqLayout[],
  graphical: number | string | undefined,
): EqLayout | null {
  if (graphical === undefined) return null;
  return layouts.find((l) => l.name === String(graphical)) ?? null;
}

/**
 * Slider label: below 1000 Hz up to 3 significant digits ("20", "31.5", "887"); from 1000 Hz `k`
 * with up to 3 significant digits, trailing zeros dropped ("1k", "1.25k", "4.61k", "12.5k").
 */
export function bandLabel(freqHz: number): string {
  if (freqHz < 1000) return String(Number(freqHz.toPrecision(3)));
  return `${Number((freqHz / 1000).toPrecision(3))}k`;
}

/** "LS" / "HS" for shelves (FILTER_TYPE_SHORT), null for peaking. */
export function bandTag(type: string): string | null {
  return type === "low-shelf" || type === "high-shelf" ? FILTER_TYPE_SHORT[type] : null;
}

/** One slider of the bank. */
export interface GraphicBandView {
  /** From the layout. */
  type: EqFilterType;
  freq_hz: number;
  q: number;
  /** The real value; 0 when the band has no filter. */
  gain_db: number;
  /** `gain_db` clamped to ±GRAPHIC_WINDOW_DB (the slider position). */
  shown: number;
  /** `gain_db` beyond the window. */
  outside: boolean;
}

/**
 * Matches each filter to a band. null (broken) when any filter: is not a table with a numeric
 * gain_db; has a type or freq_hz that is not exactly a band's; has a q that is not exactly that
 * band's q; has `channels`; or hits a band already taken. Bands without a filter are 0 dB.
 */
export function graphicBands(p: PresetValue, layout: EqLayout): GraphicBandView[] | null {
  const gains: (number | null)[] = layout.bands.map(() => null);
  for (const f of p.filters) {
    if (!isTable(f) || !isFiniteNumber(f.gain_db) || f.channels !== undefined) return null;
    const i = layout.bands.findIndex((b) => onBand(f, b));
    if (i < 0 || gains[i] !== null) return null;
    if (f.q !== undefined && f.q !== layout.bands[i]?.q) return null;
    gains[i] = f.gain_db;
  }
  return layout.bands.map((b, i) => {
    const gain_db = gains[i] ?? 0;
    const shown = windowed(gain_db);
    return { type: b.type, freq_hz: b.freq_hz, q: b.q, gain_db, shown, outside: shown !== gain_db };
  });
}

/**
 * The complete form with band `index` at `gain` (rounded to 0.01 dB, clamped to the config
 * limits): every band in layout order with type, freq_hz, gain_db and the exact q; other gains
 * and unknown keys kept. Precondition: graphicBands(p, layout) !== null. Keeps description and
 * graphical as written.
 */
export function setBandGain(
  p: PresetValue,
  layout: EqLayout,
  index: number,
  gain: number,
): PresetValue {
  const filters = layout.bands.map((b, i): FilterValue => {
    const f = p.filters.find((x) => onBand(x, b));
    const out: FilterValue = { type: b.type, freq_hz: b.freq_hz, gain_db: 0, q: b.q, ...f };
    if (i === index) out.gain_db = clampValue("gain_db", roundValue("gain_db", gain));
    return out;
  });
  return { ...p, filters };
}

/**
 * One keyboard/wheel step from the real gain `current` (stepValue on "gain_db"). Inside the
 * window the result is clamped to the window; from outside it a step toward the window moves the
 * real value (−20 → −19.9) and a step away returns null. null too when the gain would not change.
 */
export function stepBandGain(current: number, direction: 1 | -1, size: StepSize): number | null {
  const inside = Math.abs(current) <= GRAPHIC_WINDOW_DB;
  if (!inside && Math.sign(current) === direction) return null;
  const next = stepValue("gain_db", current, direction, size);
  const result = inside ? windowed(next) : next;
  return result === current ? null : result;
}

/** Pointer position → gain: 0 = bottom (−12) … 1 = top (+12), rounded to 0.1 dB, clamped to the window. */
export function gainAtFraction(fraction: number): number {
  const db = (2 * fraction - 1) * GRAPHIC_WINDOW_DB;
  return windowed(Math.round(db * 10) / 10) + 0;
}

/** Slider position of a shown gain: −12 → 0, +12 → 1. */
export function fractionOfGain(shown: number): number {
  return (shown + GRAPHIC_WINDOW_DB) / (2 * GRAPHIC_WINDOW_DB);
}

/**
 * Drops `graphical`; a filter that resolves to a band of `layout` (type and freq_hz exact, no
 * channels) and has no q gets the band's q, so the sound does not change. Everything else is
 * untouched. `layout` null only drops graphical.
 */
export function convertToParametric(p: PresetValue, layout: EqLayout | null): PresetValue {
  const filters = p.filters.map((f) => {
    if (layout === null || f.q !== undefined || f.channels !== undefined) return f;
    const band = layout.bands.find((b) => onBand(f, b));
    return band === undefined ? f : { ...f, q: band.q };
  });
  return { description: p.description, filters };
}

/** A new graphical preset: graphical = layout.layout, every band at 0 dB with type, freq_hz, gain_db, q. */
export function newGraphicalPreset(layout: EqLayout, description: string | null): PresetValue {
  const filters = layout.bands.map(
    (b): FilterValue => ({ type: b.type, freq_hz: b.freq_hz, gain_db: 0, q: b.q }),
  );
  return { description, graphical: layout.layout, filters };
}
