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

/** Default [-12, 12], widened in 6 dB steps to cover the curves (cap +24 / -36). */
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
  if (max > hi) hi = Math.min(24, hi + Math.ceil((max - hi) / DB_STEP) * DB_STEP);
  if (min < lo) lo = Math.max(-36, lo - Math.ceil((lo - min) / DB_STEP) * DB_STEP);
  return [lo, hi];
}

/** Linear: hi → 0, lo → height. */
export function yOfDb(db: number, lo: number, hi: number, height: number): number {
  return ((hi - db) / (hi - lo)) * height;
}

export function dbOfY(y: number, lo: number, hi: number, height: number): number {
  return hi - (y / height) * (hi - lo);
}

/** Tick labels: 20, 50, ..., "1k", "2k", ..., "20k". */
export function freqLabel(f: number): string {
  return f >= 1000 ? `${f / 1000}k` : String(f);
}
