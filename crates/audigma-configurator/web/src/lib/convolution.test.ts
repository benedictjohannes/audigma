import { describe, expect, test } from "bun:test";
import type { ConvolutionResponse } from "../generated/types";
import {
  convolutionCurves,
  convolutionGainText,
  convolutionPresetNames,
  existsText,
  fileToBase64,
  importRequest,
  pickConvolution,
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
    "convolution.presets": { room: { file: "a.wav" }, cans: { file: "b.wav" } },
  };
  test("names are sorted and pick prefers the URL, then the selected preset", () => {
    expect(convolutionPresetNames(set)).toEqual(["cans", "room"]);
    expect(convolutionPresetNames({})).toEqual([]);
    expect(pickConvolution(set, "cans")).toBe("cans");
    expect(pickConvolution(set, "gone")).toBe("room");
    expect(pickConvolution({ ...set, "convolution.preset": "off" }, null)).toBe("cans");
    expect(pickConvolution({}, null)).toBeNull();
  });
});

describe("curves and text", () => {
  test("one curve per channel with its own color", () => {
    const c = convolutionCurves(response());
    expect(c.map((x) => x.position)).toEqual(["FL", "FR"]);
    expect(c[0]?.color).not.toBe(c[1]?.color);
    expect(c[1]?.magnitudeDb).toEqual([0, -2]);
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
