import type { ConfigValue, EqCurrentResponse, EqResponse } from "../generated/types";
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

/** `L` / `R` for exactly ["FL", "FR"], else the token. */
export function channelLabel(positions: readonly string[], position: string): string {
  const stereo = positions.length === 2 && positions[0] === "FL" && positions[1] === "FR";
  if (stereo && position === "FL") return "L";
  if (stereo && position === "FR") return "R";
  return position;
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
  const positions = positionsOf(combined);
  const names: Record<Part, string> = {
    preset: "",
    primary: `primary ${c.primary?.preset ?? ""}`,
    overlay: `overlay ${c.overlay?.preset ?? ""}`,
    combined: "combined",
  };
  return previewCurves(c, view).map((x) => ({
    key: x.key,
    label:
      view === "all" && x.position !== null ? channelLabel(positions, x.position) : names[x.part],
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
  return {
    description: typeof p.description === "string" ? p.description : null,
    filters: filters as FilterValue[],
  };
}

/** The table to send for `eq.presets.<name>`: no `description` when null or empty. */
export function presetTable(p: PresetValue): ConfigValue {
  const out: { [key: string]: ConfigValue } = {};
  if (p.description !== null && p.description !== "") out.description = p.description;
  out.filters = p.filters;
  return out;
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
  /** Why it cannot be unchecked (the last checked one), or null. */
  disabled: string | null;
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

export function channelsView(
  p: PresetValue,
  i: number,
  positions: readonly string[],
): ChannelsView {
  const list = tokens(p, i);
  const unknown = (list ?? []).filter((t) => !positions.includes(t));
  const known = (list ?? []).filter((t) => positions.includes(t));
  const checkedCount = list === null ? positions.length : known.length;
  const toggles = positions.map((position): ChannelToggle => {
    const checked = list === null || known.includes(position);
    const keep = list === null ? [] : unknown;
    const set = checked
      ? positions.filter((x) => (list === null || known.includes(x)) && x !== position)
      : positions.filter((x) => known.includes(x) || x === position);
    const all = set.length === positions.length && keep.length === 0;
    return {
      position,
      checked,
      disabled: checked && checkedCount === 1 ? "at least one channel is required" : null,
      next: setFilterChannels(p, i, all ? null : [...set, ...keep]),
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
