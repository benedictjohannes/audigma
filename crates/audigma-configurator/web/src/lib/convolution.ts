// Pure helpers of the convolution UI: preset rows, curves, texts and the import request.

import type {
  ConvolutionImportExists,
  ConvolutionImportRequest,
  ConvolutionPreset,
  ConvolutionResponse,
} from "../generated/types";
import type { Values } from "./catalog";
import { type Curve, channelColor, dbRange, positionColor } from "./eq";

/** Names of the draft's convolution presets, sorted. */
export function convolutionPresetNames(set: Values): string[] {
  const table = set["convolution.presets"];
  if (table === null || typeof table !== "object" || Array.isArray(table)) return [];
  return Object.keys(table).sort();
}

/** The preset `convolution.preset` selects, or `null` for `off` / unset. */
export function selectedConvolution(set: Values): string | null {
  const v = set["convolution.preset"];
  return typeof v === "string" && v !== "off" ? v : null;
}

/** Whether every channel has the same magnitude curve (one IR serves every channel). */
export function isUniform(r: ConvolutionResponse): boolean {
  const first = r.channels[0];
  return (
    first !== undefined &&
    r.channels.every((c) => c.magnitude_db.every((v, i) => v === first.magnitude_db[i]))
  );
}

/**
 * Solid curves colored like the EQ plots: one per channel position, or a single curve for every
 * channel when they all coincide (so the first is not hidden under the next).
 */
export function convolutionCurves(r: ConvolutionResponse): Curve[] {
  const first = r.channels[0];
  if (first !== undefined && isUniform(r)) {
    return [
      {
        key: "preset:all",
        part: "preset",
        position: null,
        color: channelColor(0),
        style: "solid",
        magnitudeDb: first.magnitude_db,
      },
    ];
  }
  const positions = r.channels.map((c) => c.position);
  return r.channels.map((c, i) => ({
    key: `preset:${c.position}:${i}`,
    part: "preset" as const,
    position: c.position,
    color: positionColor(positions, c.position),
    style: "solid" as const,
    magnitudeDb: c.magnitude_db,
  }));
}

/**
 * Where the plotted curves peak: the frequency of the highest sample and its level. `null` without
 * samples. The response carries no frequency for `peak_gain_db`, so the marker is the plotted max.
 */
export function peakMarker(r: ConvolutionResponse): { freqHz: number; db: number } | null {
  let best: { freqHz: number; db: number } | null = null;
  for (const c of r.channels)
    c.magnitude_db.forEach((db, i) => {
      const f = r.freqs_hz[i];
      if (f !== undefined && (best === null || db > best.db)) best = { freqHz: f, db };
    });
  return best;
}

/**
 * The plot's dB range: the EQ plot's range for the curves, widened in 6 dB steps (without the EQ
 * plot's cap) so the peak and auto preamp reference lines stay inside.
 */
export function convolutionRange(
  r: ConvolutionResponse,
  curves: readonly Curve[],
): [number, number] {
  let [lo, hi] = dbRange(curves);
  if (r.peak_gain_db !== null && r.peak_gain_db + 1 > hi)
    hi += Math.ceil((r.peak_gain_db + 1 - hi) / 6) * 6;
  if (r.preamp_db !== null && r.preamp_db - 1 < lo) lo -= Math.ceil((lo - r.preamp_db + 1) / 6) * 6;
  return [lo, hi];
}

/** The legend of `convolutionCurves`: positions, or "all channels" for the single curve. */
export function convolutionLegend(curves: readonly Curve[]) {
  return curves.map((c) => ({
    key: c.key,
    label: c.position ?? "all channels",
    color: c.color,
    style: c.style,
  }));
}

export type PinState = "pinned" | "partial" | "unpinned";

export interface PresetRow {
  name: string;
  description: string;
  /** `file`: one IR for every channel; `channels`: one file per position. */
  files: { position: string | null; file: string }[];
  pin: PinState;
}

const text = (v: unknown): v is string => typeof v === "string" && v !== "";

/** One row per draft preset, sorted by name: description, source files (read only) and pin state. */
export function presetRows(set: Values): PresetRow[] {
  const table = set["convolution.presets"] as Record<string, unknown> | undefined;
  return convolutionPresetNames(set).map((name) => {
    const p = (table?.[name] ?? {}) as ConvolutionPreset;
    const files: PresetRow["files"] = [];
    const pins: boolean[] = [];
    if (p.channels != null && typeof p.channels === "object") {
      for (const [position, c] of Object.entries(p.channels)) {
        const file = typeof c === "string" ? c : (c?.file ?? "");
        files.push({ position, file });
        pins.push(typeof c === "object" && c !== null && text(c.sha256));
      }
    } else if (text(p.file)) {
      files.push({ position: null, file: p.file });
      pins.push(text(p.sha256));
    }
    const some = pins.some(Boolean);
    const pin = some ? (pins.every(Boolean) ? "pinned" : "partial") : "unpinned";
    return { name, description: text(p.description) ? p.description : "", files, pin };
  });
}

/** The edit that deletes a preset; deleting the selected one also unsets `convolution.preset`. */
export function deletePresetEdit(set: Values, name: string): { set: Values; unset: string[] } {
  const unset = [`convolution.presets.${name}`];
  if (selectedConvolution(set) === name) unset.push("convolution.preset");
  return { set: {}, unset };
}

function signed(db: number): string {
  const mag = Math.abs(db).toFixed(1);
  return mag === "0.0" || db >= 0 ? mag : `\u2212${mag}`;
}

/** "peak +3.2 dB, auto preamp −3.4 dB at 48 kHz" (the preamp is computed at the source rate). */
export function convolutionGainText(r: ConvolutionResponse): string | null {
  if (r.peak_gain_db === null || r.preamp_db === null || r.source_rate_hz === null) return null;
  const peak = r.peak_gain_db >= 0 ? `+${signed(r.peak_gain_db)}` : signed(r.peak_gain_db);
  return `peak ${peak} dB, auto preamp ${signed(r.preamp_db)} dB at ${r.source_rate_hz / 1000} kHz`;
}

export const PREAMP_NOTE =
  "The daemon computes the preamp for each running rate, so its applied value can differ slightly from this one.";

/** A preset name from a file name: the stem, with every other character turned into `-`, at most 32. */
export function suggestPresetName(fileName: string): string {
  const leaf = fileName.split(/[\\/]/).pop() ?? "";
  const stem = leaf.replace(/\.[^.]*$/, "");
  const name = stem
    .replace(/[^A-Za-z0-9_-]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 32);
  return name === "off" ? "" : name;
}

export interface ImportPick {
  fileName: string;
  /** Base64 of the file's bytes. */
  data: string;
  position: string;
}

/** The import request: one file without a position, or every file with its (trimmed) position. */
export function importRequest(
  name: string,
  description: string,
  overwrite: boolean,
  picks: readonly ImportPick[],
): ConvolutionImportRequest {
  const single = picks.length === 1;
  return {
    name,
    description: description.trim() === "" ? null : description.trim(),
    overwrite,
    files: picks.map((p) => ({
      position: single ? null : p.position.trim(),
      file_name: p.fileName,
      data_base64: p.data,
    })),
  };
}

/** What a 409 of the import refuses to replace, as one sentence; `null` when the body is not one. */
export function existsText(body: unknown): string | null {
  const b = body as Partial<ConvolutionImportExists> | null;
  if (b === null || typeof b !== "object" || !Array.isArray(b.files)) return null;
  const parts = [...b.files.map((f) => `\`${f}\``), ...(b.preset ? ["the preset"] : [])];
  return parts.length === 0 ? null : `Would replace ${parts.join(", ")}.`;
}

/** Standard base64 of a file's bytes, in chunks so no huge argument list is built. */
export async function fileToBase64(file: Blob): Promise<string> {
  const bytes = new Uint8Array(await file.arrayBuffer());
  let out = "";
  const chunk = 0x8000;
  for (let i = 0; i < bytes.length; i += chunk) {
    out += String.fromCharCode(...bytes.subarray(i, i + chunk));
  }
  return btoa(out);
}
