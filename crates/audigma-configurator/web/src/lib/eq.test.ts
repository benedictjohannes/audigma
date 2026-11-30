import { describe, expect, test } from "bun:test";
import type { EqCurrentResponse, EqResponse } from "../generated/types";
import type { Values } from "./catalog";
import {
  type Curve,
  channelColor,
  dbOfY,
  dbRange,
  EQ_FREQ_MAX,
  EQ_FREQ_MIN,
  EQ_PALETTE,
  errorsUnder,
  FREQ_TICKS,
  freqLabel,
  freqOfX,
  positionColor,
  positionsOf,
  presetCurves,
  presetNameProblem,
  presetNames,
  previewCurves,
  renameEdit,
  setAsButtons,
  slotChips,
  slotPreset,
  under,
  uniqueName,
  xOfFreq,
  yOfDb,
} from "./eq";

const BLUE = "#0072B2";
const VERMILLION = "#D55E00";

const resp = (uniform: boolean, chans: [string, number[]][]): EqResponse => ({
  channels: chans.map(([position, magnitude_db]) => ({ position, magnitude_db })),
  uniform,
  preamp_db: 0,
  skipped: [],
});
const current = (o: Partial<EqCurrentResponse>): EqCurrentResponse => ({
  freqs_hz: [],
  preamp_rate_hz: 48000,
  enabled: true,
  primary: null,
  overlay: null,
  combined: null,
  ...o,
});
const parts = (cs: Curve[]) => cs.map((c) => `${c.part}:${c.position}:${c.style}:${c.color}`);

describe("palette", () => {
  test("cycles past six", () => {
    expect(channelColor(0)).toBe(BLUE);
    expect(channelColor(1)).toBe(VERMILLION);
    expect(channelColor(6)).toBe(EQ_PALETTE[0]);
    expect(channelColor(13)).toBe(EQ_PALETTE[1]);
  });
});

describe("preset names", () => {
  test("rules", () => {
    expect(presetNameProblem("hd650_v2-a", [])).toBeNull();
    expect(presetNameProblem("a".repeat(32), [])).toBeNull();
    expect(presetNameProblem("", [])).not.toBeNull();
    expect(presetNameProblem("off", [])).not.toBeNull();
    expect(presetNameProblem("a".repeat(33), [])).not.toBeNull();
    expect(presetNameProblem("a b", [])).not.toBeNull();
    expect(presetNameProblem("é", [])).not.toBeNull();
    expect(presetNameProblem("x", ["x", "y"])).not.toBeNull();
    expect(presetNameProblem("z", ["x", "y"])).toBeNull();
  });
  test("uniqueName", () => {
    expect(uniqueName("a", ["b"])).toBe("a");
    expect(uniqueName("a", ["a"])).toBe("a-2");
    expect(uniqueName("a", ["a", "a-2"])).toBe("a-3");
    const long = "a".repeat(32);
    const got = uniqueName(long, [long]);
    expect(got).toBe(`${"a".repeat(30)}-2`);
    expect(got.length).toBe(32);
    expect(uniqueName(long, [long, got])).toBe(`${"a".repeat(30)}-3`);
    const over = `${long}-copy`;
    expect(uniqueName(over, [])).toBe(long);
    expect(uniqueName(over, [long])).toBe(`${"a".repeat(30)}-2`);
  });
});

const table = { b: { description: "B", filters: [] }, a: { filters: [] }, C: { filters: [] } };

describe("slots", () => {
  test("slotPreset", () => {
    expect(slotPreset("x")).toBe("x");
    expect(slotPreset("off")).toBeNull();
    expect(slotPreset("")).toBeNull();
    expect(slotPreset(undefined)).toBeNull();
    expect(slotPreset(3)).toBeNull();
  });
  test("presetNames sorts and tolerates junk", () => {
    expect(presetNames({ "eq.presets": table })).toEqual(["a", "b", "C"]);
    expect(presetNames({})).toEqual([]);
    expect(presetNames({ "eq.presets": "x" })).toEqual([]);
    expect(presetNames({ "eq.presets": [1] })).toEqual([]);
  });
  test("chips: unset and off are disabled", () => {
    const [p, o] = slotChips({ "eq.presets": table, "eq.overlay": "off" }, "a");
    expect(p).toEqual({
      slot: "primary",
      preset: null,
      missing: false,
      duplicate: false,
      active: false,
      disabled: true,
    });
    expect(o.preset).toBeNull();
    expect(o.disabled).toBe(true);
  });
  test("chips: missing, active, duplicate", () => {
    const set: Values = { "eq.presets": table, "eq.primary": "a", "eq.overlay": "gone" };
    const [p, o] = slotChips(set, "a");
    expect(p).toMatchObject({ preset: "a", active: true, disabled: false, missing: false });
    expect(o).toMatchObject({ preset: "gone", missing: true, disabled: true, active: false });
    const dup = slotChips({ ...set, "eq.overlay": "a" }, "b");
    expect(dup[1]).toMatchObject({ duplicate: true, active: false, disabled: false });
    expect(dup[0].duplicate).toBe(false);
  });
});

describe("set as", () => {
  test("pressed clears to off, unpressed names the preset", () => {
    const [p, o] = setAsButtons({ "eq.primary": "a" }, "a");
    expect(p).toEqual({
      slot: "primary",
      pressed: true,
      disabled: null,
      edit: { "eq.primary": "off" },
    });
    expect(o).toEqual({
      slot: "overlay",
      pressed: false,
      disabled: "already primary",
      edit: { "eq.overlay": "a" },
    });
  });
  test("overlay is free when primary names another preset", () => {
    const [, o] = setAsButtons({ "eq.primary": "b" }, "a");
    expect(o.disabled).toBeNull();
    expect(o.edit).toEqual({ "eq.overlay": "a" });
  });
  test("overlay pressed and duplicate can still be cleared", () => {
    const [p, o] = setAsButtons({ "eq.primary": "a", "eq.overlay": "a" }, "a");
    expect(p.pressed).toBe(true);
    expect(o).toMatchObject({ pressed: true, disabled: null, edit: { "eq.overlay": "off" } });
  });
});

describe("renameEdit", () => {
  const set: Values = { "eq.presets": table, "eq.primary": "a", "eq.overlay": "b" };
  test("slots follow", () => {
    expect(renameEdit(set, "a", "z")).toEqual({
      set: { "eq.presets.z": table.a, "eq.primary": "z" },
      unset: ["eq.presets.a"],
    });
  });
  test("both slots naming it", () => {
    const r = renameEdit({ ...set, "eq.overlay": "a" }, "a", "z");
    expect(r.set["eq.primary"]).toBe("z");
    expect(r.set["eq.overlay"]).toBe("z");
  });
  test("neither slot", () => {
    const r = renameEdit(set, "C", "z");
    expect(Object.keys(r.set)).toEqual(["eq.presets.z"]);
    expect(r.unset).toEqual(["eq.presets.C"]);
  });
  test("absent source throws", () => {
    expect(() => renameEdit(set, "nope", "z")).toThrow();
    expect(() => renameEdit({}, "a", "z")).toThrow();
  });
});

describe("issue paths", () => {
  const items = [
    { path: "eq.presets.a", id: 1 },
    { path: "eq.presets.a.filters[0].q", id: 2 },
    { path: "eq.presets.a[0]", id: 3 },
    { path: "eq.presets.ab", id: 4 },
    { path: "eq.presets.ab.filters", id: 5 },
    { path: null, id: 6 },
  ];
  test("under respects boundaries", () => {
    expect(under(items, "eq.presets.a").map((i) => i.id)).toEqual([1, 2, 3]);
    expect(under(items, "eq.presets.ab").map((i) => i.id)).toEqual([4, 5]);
    expect(under(items, "eq.presets.x")).toEqual([]);
  });
  test("errorsUnder", () => {
    const e = { "eq.presets.a.filters": "too many", "eq.presets.ab": "x", "eq.primary": "y" };
    expect(errorsUnder(e, "eq.presets.a")).toEqual([["eq.presets.a.filters", "too many"]]);
    expect(errorsUnder(e, "eq.primary")).toEqual([["eq.primary", "y"]]);
  });
});

describe("curves", () => {
  const stereo = resp(false, [
    ["FL", [1, 2]],
    ["FR", [3, 4]],
  ]);
  test("positions", () => {
    expect(
      positionsOf(
        resp(false, [
          ["FL", []],
          ["FR", []],
          ["FL", []],
        ]),
      ),
    ).toEqual(["FL", "FR"]);
    expect(positionColor(["FL", "FR"], "FR")).toBe(VERMILLION);
    expect(positionColor(["FL", "FR"], "RL")).toBe(BLUE);
  });
  test("preset: uniform all is one curve from the first channel", () => {
    const r = resp(true, [
      ["FL", [1]],
      ["FR", [1]],
    ]);
    expect(presetCurves(r, "all")).toEqual([
      {
        key: "preset:all",
        part: "preset",
        position: null,
        color: BLUE,
        style: "solid",
        magnitudeDb: [1],
      },
    ]);
    expect(presetCurves(resp(true, []), "all")).toEqual([]);
  });
  test("preset: per-channel all", () => {
    const cs = presetCurves(stereo, "all");
    expect(parts(cs)).toEqual([`preset:FL:solid:${BLUE}`, `preset:FR:solid:${VERMILLION}`]);
    expect(cs.map((c) => c.magnitudeDb)).toEqual([
      [1, 2],
      [3, 4],
    ]);
    expect(new Set(cs.map((c) => c.key)).size).toBe(2);
  });
  test("preset: duplicate positions use the first occurrence", () => {
    const r = resp(false, [
      ["FL", [1]],
      ["FL", [9]],
    ]);
    expect(presetCurves(r, "all").map((c) => c.magnitudeDb)).toEqual([[1]]);
  });
  test("preset: one position", () => {
    expect(parts(presetCurves(stereo, "FR"))).toEqual([`preset:FR:solid:${VERMILLION}`]);
    expect(presetCurves(stereo, "RL")).toEqual([]);
  });

  const uni = resp(true, [
    ["FL", [1]],
    ["FR", [1]],
  ]);
  const wide = resp(false, [
    ["FL", [5]],
    ["FR", [6]],
  ]);
  const comb = resp(false, [
    ["FL", [7]],
    ["FR", [8]],
  ]);
  test("preview: combined null is empty", () => {
    expect(previewCurves(current({ primary: { preset: "a", response: uni } }), "all")).toEqual([]);
    expect(previewCurves(current({}), "FL")).toEqual([]);
  });
  test("preview all, not channel-specific: three curves, first color", () => {
    const c = current({
      primary: { preset: "a", response: uni },
      overlay: {
        preset: "b",
        response: resp(true, [
          ["FL", [2]],
          ["FR", [2]],
        ]),
      },
      combined: resp(true, [
        ["FL", [3]],
        ["FR", [3]],
      ]),
    });
    const cs = previewCurves(c, "all");
    expect(parts(cs)).toEqual([
      `primary:null:dashed:${BLUE}`,
      `overlay:null:dotted:${BLUE}`,
      `combined:null:solid:${BLUE}`,
    ]);
    expect(cs.map((x) => x.magnitudeDb)).toEqual([[1], [2], [3]]);
  });
  test("preview all: null overlay skipped", () => {
    const c = current({
      primary: { preset: "a", response: uni },
      combined: resp(true, [["FL", [3]]]),
    });
    expect(parts(previewCurves(c, "all"))).toEqual([
      `primary:null:dashed:${BLUE}`,
      `combined:null:solid:${BLUE}`,
    ]);
  });
  test("preview all, channel-specific: only combined per channel", () => {
    const c = current({
      primary: { preset: "a", response: uni },
      overlay: { preset: "b", response: wide },
      combined: comb,
    });
    expect(parts(previewCurves(c, "all"))).toEqual([
      `combined:FL:solid:${BLUE}`,
      `combined:FR:solid:${VERMILLION}`,
    ]);
  });
  test("preview position: all three parts in the channel color", () => {
    const c = current({
      primary: { preset: "a", response: wide },
      overlay: { preset: "b", response: wide },
      combined: comb,
    });
    const cs = previewCurves(c, "FR");
    expect(parts(cs)).toEqual([
      `primary:FR:dashed:${VERMILLION}`,
      `overlay:FR:dotted:${VERMILLION}`,
      `combined:FR:solid:${VERMILLION}`,
    ]);
    expect(cs.map((x) => x.magnitudeDb)).toEqual([[6], [6], [8]]);
  });
  test("preview position: null part and missing position skipped", () => {
    const c = current({ primary: { preset: "a", response: wide }, combined: comb });
    expect(parts(previewCurves(c, "FL"))).toEqual([
      `primary:FL:dashed:${BLUE}`,
      `combined:FL:solid:${BLUE}`,
    ]);
    expect(previewCurves(c, "RL")).toEqual([]);
  });
});

describe("axes", () => {
  test("endpoints and decades", () => {
    expect(xOfFreq(EQ_FREQ_MIN, 800)).toBeCloseTo(0, 9);
    expect(xOfFreq(EQ_FREQ_MAX, 800)).toBeCloseTo(800, 9);
    const decade = xOfFreq(100, 800) - xOfFreq(10, 800);
    expect(xOfFreq(1000, 800) - xOfFreq(100, 800)).toBeCloseTo(decade, 9);
  });
  test("freqOfX inverts xOfFreq and clamps", () => {
    for (const f of FREQ_TICKS) expect(freqOfX(xOfFreq(f, 640), 640)).toBeCloseTo(f, 6);
    expect(freqOfX(-50, 640)).toBeCloseTo(EQ_FREQ_MIN, 9);
    expect(freqOfX(9999, 640)).toBeCloseTo(EQ_FREQ_MAX, 6);
  });
  test("db axis round-trips, hi at the top", () => {
    expect(yOfDb(12, -12, 12, 240)).toBe(0);
    expect(yOfDb(-12, -12, 12, 240)).toBe(240);
    expect(yOfDb(0, -12, 12, 240)).toBe(120);
    for (const db of [-30, -3.5, 0, 17])
      expect(dbOfY(yOfDb(db, -36, 24, 300), -36, 24, 300)).toBeCloseTo(db, 9);
  });
  test("dbRange default, widening and caps", () => {
    const r = (...v: number[]) => [{ magnitudeDb: v }];
    expect(dbRange([])).toEqual([-12, 12]);
    expect(dbRange(r(3, -3))).toEqual([-12, 12]);
    expect(dbRange(r(12, -12))).toEqual([-12, 12]);
    expect(dbRange(r(12.1))).toEqual([-12, 18]);
    expect(dbRange(r(18))).toEqual([-12, 18]);
    expect(dbRange(r(19))).toEqual([-12, 24]);
    expect(dbRange(r(60))).toEqual([-12, 24]);
    expect(dbRange(r(-13))).toEqual([-18, 12]);
    expect(dbRange(r(-30))).toEqual([-30, 12]);
    expect(dbRange(r(-120))).toEqual([-36, 12]);
    expect(dbRange([...r(20), ...r(-20)])).toEqual([-24, 24]);
  });
  test("freqLabel", () => {
    expect(FREQ_TICKS.map(freqLabel)).toEqual([
      "20",
      "50",
      "100",
      "200",
      "500",
      "1k",
      "2k",
      "5k",
      "10k",
      "20k",
    ]);
  });
});
