// Pure helpers of the convolution panel: preset names, curves, texts and the import request.

import type {
  ConvolutionImportExists,
  ConvolutionImportRequest,
  ConvolutionResponse,
} from "../generated/types";
import type { Values } from "./catalog";
import { type Curve, positionColor } from "./eq";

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

/** The preset the panel shows: the URL's choice when it exists, else the selected one, else the first. */
export function pickConvolution(set: Values, chosen: string | null): string | null {
  const names = convolutionPresetNames(set);
  if (chosen !== null && names.includes(chosen)) return chosen;
  const sel = selectedConvolution(set);
  if (sel !== null && names.includes(sel)) return sel;
  return names[0] ?? null;
}

/** One solid curve per channel position, colored like the EQ plots. */
export function convolutionCurves(r: ConvolutionResponse): Curve[] {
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
