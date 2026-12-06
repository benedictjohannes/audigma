import { describe, expect, test } from "bun:test";
import type { ConvolutionResponse } from "../generated/types";
import {
  convolutionCurves,
  convolutionGainText,
  convolutionLegend,
  convolutionPresetNames,
  convolutionRange,
  deletePresetEdit,
  existsText,
  fileToBase64,
  importRequest,
  isUniform,
  peakMarker,
  presetRows,
  selectedConvolution,
  suggestPresetName,
} from "./convolution";

const response = (over: Partial<ConvolutionResponse> = {}): ConvolutionResponse => ({
  freqs_hz: [10, 100],
  source_rate_hz: 48000,
  channels: [
    { position: "FL", magnitude_db: [0, -1] },
    { position: "FR", magnitude_db: [0, -2] },
  ],
  files: ["/x/room.wav"],
  peak_gain_db: 3.24,
  preamp_db: -3.25,
  error: null,
  ...over,
});

describe("presets", () => {
  const set = {
    "convolution.preset": "room",
    "convolution.presets": {
      room: { file: "a.wav", sha256: "ab", description: "Living room" },
      cans: { channels: { FL: "l.wav", FR: { file: "r.wav", sha256: "cd" } } },
      plain: { file: "p.wav" },
    },
  };
  test("names are sorted; the selected preset ignores off", () => {
    expect(convolutionPresetNames(set)).toEqual(["cans", "plain", "room"]);
    expect(convolutionPresetNames({})).toEqual([]);
    expect(selectedConvolution(set)).toBe("room");
    expect(selectedConvolution({ "convolution.preset": "off" })).toBeNull();
  });
  test("rows carry the description, the files and the pin state", () => {
    const rows = presetRows(set);
    expect(rows.map((r) => [r.name, r.description, r.pin])).toEqual([
      ["cans", "", "partial"],
      ["plain", "", "unpinned"],
      ["room", "Living room", "pinned"],
    ]);
    expect(rows[0]?.files).toEqual([
      { position: "FL", file: "l.wav" },
      { position: "FR", file: "r.wav" },
    ]);
    expect(rows[2]?.files).toEqual([{ position: null, file: "a.wav" }]);
  });
  test("deleting the selected preset also unsets the selection", () => {
    expect(deletePresetEdit(set, "cans")).toEqual({
      set: {},
      unset: ["convolution.presets.cans"],
    });
    expect(deletePresetEdit(set, "room").unset).toEqual([
      "convolution.presets.room",
      "convolution.preset",
    ]);
  });
});

describe("curves and text", () => {
  test("one curve per channel with its own color", () => {
    const c = convolutionCurves(response());
    expect(c.map((x) => x.position)).toEqual(["FL", "FR"]);
    expect(c[0]?.color).not.toBe(c[1]?.color);
    expect(c[1]?.magnitudeDb).toEqual([0, -2]);
  });
  test("identical channels draw one curve", () => {
    const same = response({
      channels: [
        { position: "FL", magnitude_db: [0, -1] },
        { position: "FR", magnitude_db: [0, -1] },
      ],
    });
    expect(isUniform(same)).toBe(true);
    const c = convolutionCurves(same);
    expect(c).toHaveLength(1);
    expect(c[0]?.position).toBeNull();
    expect(convolutionLegend(c)[0]?.label).toBe("all channels");
    expect(isUniform(response())).toBe(false);
    expect(isUniform(response({ channels: [] }))).toBe(false);
  });
  test("the peak marker is the highest plotted sample", () => {
    expect(peakMarker(response())).toEqual({ freqHz: 10, db: 0 });
    expect(peakMarker(response({ channels: [] }))).toBeNull();
  });
  test("the range keeps the peak and preamp lines inside, beyond the EQ cap", () => {
    const r = response({ peak_gain_db: 31.5, preamp_db: -31.6 });
    expect(convolutionRange(r, convolutionCurves(r))).toEqual([-36, 36]);
    const calm = response({ peak_gain_db: 1, preamp_db: -1 });
    expect(convolutionRange(calm, convolutionCurves(calm))).toEqual([-12, 12]);
  });
  test("gain text names the rate and uses a real minus sign", () => {
    expect(convolutionGainText(response())).toBe(
      "peak +3.2 dB, auto preamp \u22123.3 dB at 48 kHz",
    );
    expect(convolutionGainText(response({ peak_gain_db: null }))).toBeNull();
  });
});

describe("import", () => {
  test("a name from a file name keeps only the allowed characters", () => {
    expect(suggestPresetName("C:\\IR\\My Room (v2).wav")).toBe("My-Room-v2");
    expect(suggestPresetName("off.wav")).toBe("");
    expect(suggestPresetName("a".repeat(40).concat(".wav"))).toHaveLength(32);
  });
  test("one file has no position, several each carry theirs", () => {
    const one = importRequest("room", " ", false, [
      { fileName: "a.wav", data: "AA==", position: "" },
    ]);
    expect(one.description).toBeNull();
    expect(one.files).toEqual([{ position: null, file_name: "a.wav", data_base64: "AA==" }]);
    const two = importRequest("room", "d", true, [
      { fileName: "l.wav", data: "AA==", position: " FL " },
      { fileName: "r.wav", data: "AQ==", position: "FR" },
    ]);
    expect(two.overwrite).toBe(true);
    expect(two.files.map((f) => f.position)).toEqual(["FL", "FR"]);
  });
  test("a 409 body reads as what would be replaced", () => {
    expect(existsText({ error: "x", files: ["ir/a.wav"], preset: true })).toBe(
      "Would replace `ir/a.wav`, the preset.",
    );
    expect(existsText({ error: "busy" })).toBeNull();
    expect(existsText(null)).toBeNull();
  });
  test("base64 of a blob matches btoa across the chunk boundary", async () => {
    const bytes = new Uint8Array(0x8000 * 2 + 5).map((_, i) => i % 251);
    const want = btoa(String.fromCharCode(...bytes.subarray(0, 100)));
    expect((await fileToBase64(new Blob([bytes.subarray(0, 100)]))).length).toBe(want.length);
    const big = await fileToBase64(new Blob([bytes]));
    expect(Buffer.from(big, "base64").equals(Buffer.from(bytes))).toBe(true);
  });
});
