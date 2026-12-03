import { describe, expect, test } from "bun:test";
import type { EqCurrentResponse, EqLayout, EqResponse } from "../generated/types";
import type { Values } from "./catalog";
import {
  addFilter,
  addFilterAt,
  addFilterRefusal,
  applyDraftEdit,
  bandHandles,
  bandLabel,
  bandTag,
  type Curve,
  channelColor,
  channelsView,
  clampValue,
  convertToParametric,
  createEditQueue,
  curvePath,
  type DraftEdit,
  dbOfY,
  dbRange,
  dbTicks,
  deleteBlocker,
  dragValues,
  EQ_FREQ_MAX,
  EQ_FREQ_MIN,
  EQ_PALETTE,
  errorsUnder,
  FILTER_TYPE_SHORT,
  FILTER_TYPES,
  type FilterValue,
  FREQ_TICKS,
  fallbackView,
  fractionOfGain,
  freqLabel,
  freqLabelShown,
  freqOfX,
  GRAPHIC_WINDOW_DB,
  gainAtFraction,
  graphicBands,
  HANDLE_CLICK_PX,
  handleLabel,
  handlePoint,
  hasGain,
  importedPreset,
  importTarget,
  isClick,
  isTypingTarget,
  layoutOf,
  lineText,
  newGraphicalPreset,
  nudge,
  type PresetValue,
  parseNumberText,
  pickSelection,
  popoverPlacement,
  popoverWidth,
  positionColor,
  positionsOf,
  preampNote,
  preampText,
  presetCurves,
  presetNameProblem,
  presetNames,
  presetTable,
  presetValue,
  previewCurves,
  previewLegend,
  removeChannelToken,
  removeFilter,
  renameEdit,
  roundValue,
  setAsButtons,
  setBandGain,
  setDescription,
  setFilterChannels,
  setFilterNumber,
  setFilterType,
  setFilterValues,
  skippedIndexes,
  slotChips,
  slotPreset,
  stepBandGain,
  stepSize,
  stepValue,
  under,
  uniqueName,
  wheelSteps,
  withValues,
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
    expect(dbRange(r(10))).toEqual([-12, 12]);
    expect(dbRange(r(11.5))).toEqual([-12, 18]);
    expect(dbRange(r(12, -12))).toEqual([-18, 18]);
    expect(dbRange(r(17))).toEqual([-12, 18]);
    expect(dbRange(r(18))).toEqual([-12, 24]);
    expect(dbRange(r(60))).toEqual([-12, 24]);
    expect(dbRange(r(-10))).toEqual([-12, 12]);
    expect(dbRange(r(-12))).toEqual([-18, 12]);
    expect(dbRange(r(-30))).toEqual([-36, 12]);
    expect(dbRange(r(-120))).toEqual([-36, 12]);
    expect(dbRange([...r(20), ...r(-20)])).toEqual([-24, 24]);
  });
  test("freqLabelShown thins the labels on a narrow plot", () => {
    expect(FREQ_TICKS.every((f) => freqLabelShown(f, 320))).toBe(true);
    expect(FREQ_TICKS.filter((f) => freqLabelShown(f, 319))).toEqual([20, 100, 1000, 10000]);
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

// ---- preset editing ----

const P = (filters: FilterValue[], description: string | null = null) => ({
  description,
  filters,
});
const PEAK = { type: "peaking", freq_hz: 1000, gain_db: 3 };
const POS = ["FL", "FR", "FC"];

describe("presetValue / presetTable", () => {
  test("reads a preset", () => {
    const set: Values = {
      "eq.presets": { a: { description: "d", filters: [PEAK] } },
    };
    expect(presetValue(set, "a")).toEqual({ description: "d", filters: [PEAK] });
  });
  test("junk reads as empty", () => {
    expect(presetValue({ "eq.presets": { a: 5 } }, "a")).toEqual({
      description: null,
      filters: [],
    });
    expect(presetValue({ "eq.presets": { a: { filters: "x" } } }, "a")).toEqual({
      description: null,
      filters: [],
    });
    expect(presetValue({}, "a")).toEqual({ description: null, filters: [] });
  });
  test("description is omitted when null or empty, filters always written", () => {
    expect(presetTable(P([]))).toEqual({ filters: [] });
    expect(presetTable(P([], ""))).toEqual({ filters: [] });
    expect(presetTable(P([PEAK], "x"))).toEqual({ description: "x", filters: [PEAK] });
  });
  test("unknown keys are preserved", () => {
    const f = { ...PEAK, extra: "keep", n: [1, 2] };
    const set: Values = { "eq.presets": { a: { filters: [f] } } };
    const p = setFilterNumber(presetValue(set, "a"), 0, "q", 2);
    expect(p.filters[0]).toEqual({ ...f, q: 2 });
  });
  test("setDescription", () => {
    expect(setDescription(P([]), "hi").description).toBe("hi");
    expect(setDescription(P([], "hi"), "").description).toBeNull();
  });
  test("graphical survives presetValue -> presetTable, number and string", () => {
    for (const graphical of [5, "10_winamp"]) {
      const stored = { description: "d", graphical, filters: [PEAK] };
      const p = presetValue({ "eq.presets": { a: stored } }, "a");
      expect(p.graphical).toBe(graphical);
      expect(presetTable(p)).toEqual(stored);
    }
  });
  test("absent graphical stays absent, junk is dropped", () => {
    const p = presetValue({ "eq.presets": { a: { filters: [PEAK] } } }, "a");
    expect("graphical" in p).toBe(false);
    expect(presetTable(p)).not.toHaveProperty("graphical");
    const junk = presetValue({ "eq.presets": { a: { graphical: [1], filters: [] } } }, "a");
    expect("graphical" in junk).toBe(false);
  });
  test("graphical survives edits, rename and an import drops it", () => {
    const set: Values = {
      "eq.presets": { a: { graphical: 10, filters: [{ ...PEAK, q: 1 }] } },
    };
    const edited = setFilterNumber(presetValue(set, "a"), 0, "gain_db", 6);
    expect(edited.graphical).toBe(10);
    expect(presetTable(edited)).toMatchObject({ graphical: 10 });
    expect(setDescription(edited, "x").graphical).toBe(10);
    expect(renameEdit(set, "a", "z").set["eq.presets.z"]).toEqual({
      graphical: 10,
      filters: [{ ...PEAK, q: 1 }],
    });
    const imported = importedPreset({ filters: [{ type: "peaking", freq_hz: 1 }] }, "");
    expect("graphical" in imported).toBe(false);
    expect(presetTable(imported)).not.toHaveProperty("graphical");
  });
});

describe("filter edits", () => {
  test("hasGain", () => {
    for (const t of ["peaking", "low-shelf", "high-shelf"]) expect(hasGain(t)).toBe(true);
    for (const t of ["low-pass", "high-pass", "notch", "all-pass", "x", undefined])
      expect(hasGain(t)).toBe(false);
  });
  test("numbers set and remove, input unchanged", () => {
    const p = P([{ ...PEAK, q: 1 }]);
    const a = setFilterNumber(p, 0, "freq_hz", 50);
    expect(a.filters[0]?.freq_hz).toBe(50);
    expect(p.filters[0]?.freq_hz).toBe(1000);
    const b = setFilterNumber(p, 0, "q", null);
    expect("q" in (b.filters[0] ?? {})).toBe(false);
    expect(p.filters[0]?.q).toBe(1);
  });
  test("type to a gain type keeps or adds gain", () => {
    expect(setFilterType(P([{ type: "notch", freq_hz: 5 }]), 0, "peaking").filters[0]).toEqual({
      type: "peaking",
      freq_hz: 5,
      gain_db: 0,
    });
    expect(setFilterType(P([PEAK]), 0, "low-shelf").filters[0]?.gain_db).toBe(3);
  });
  test("type to a non-gain type removes gain", () => {
    const f = setFilterType(P([PEAK]), 0, "notch").filters[0];
    expect(f).toEqual({ type: "notch", freq_hz: 1000 });
  });
  test("add filter", () => {
    const p = P(Array.from({ length: 31 }, () => PEAK));
    expect(addFilterRefusal(p)).toBeNull();
    const r = addFilter(p);
    expect("next" in r && r.next.filters.length).toBe(32);
    expect("next" in r && r.next.filters[31]).toEqual({
      type: "peaking",
      freq_hz: 1000,
      gain_db: 0,
    });
    const full = "next" in r ? r.next : p;
    expect(typeof addFilterRefusal(full)).toBe("string");
    expect("refused" in addFilter(full)).toBe(true);
  });
  test("remove filter", () => {
    const p = P([PEAK, { type: "notch", freq_hz: 5 }]);
    expect(removeFilter(p, 0).filters).toEqual([{ type: "notch", freq_hz: 5 }]);
    expect(p.filters.length).toBe(2);
  });
});

describe("channels", () => {
  const f = (channels?: string[]) => P([channels ? { ...PEAK, channels } : PEAK]);
  const click = (p: ReturnType<typeof f>, pos: string) =>
    channelsView(p, 0, POS).toggles.find((t) => t.position === pos)?.next as ReturnType<typeof f>;
  test("absent is all, every toggle checked", () => {
    const v = channelsView(f(), 0, POS);
    expect(v.all).toBe(true);
    expect(v.toggles.every((t) => t.checked)).toBe(true);
    expect(v.unknown).toEqual([]);
  });
  test("clicking a position in all selects it alone", () => {
    expect(click(f(), "FL").filters[0]?.channels).toEqual(["FL"]);
    expect(click(f(), "FC").filters[0]?.channels).toEqual(["FC"]);
  });
  test("clicking the only checked position returns to all", () => {
    expect("channels" in (click(f(["FL"]), "FL").filters[0] ?? {})).toBe(false);
  });
  test("adding the last missing position returns to all", () => {
    const two = (p: ReturnType<typeof f>, pos: string) =>
      channelsView(p, 0, ["FL", "FR"]).toggles.find((t) => t.position === pos)?.next as ReturnType<
        typeof f
      >;
    expect("channels" in (two(f(["FL"]), "FR").filters[0] ?? {})).toBe(false);
    expect("channels" in (click(f(["FL", "FC"]), "FR").filters[0] ?? {})).toBe(false);
  });
  test("three positions: all, FL, +FR, -FL", () => {
    const a = click(f(), "FL");
    expect(a.filters[0]?.channels).toEqual(["FL"]);
    const b = click(a, "FR");
    expect(b.filters[0]?.channels).toEqual(["FL", "FR"]);
    expect(click(b, "FL").filters[0]?.channels).toEqual(["FR"]);
  });
  test("adding keeps position order", () => {
    expect(click(f(["FC"]), "FL").filters[0]?.channels).toEqual(["FL", "FC"]);
  });
  test("unknown tokens stay until removed", () => {
    const p = f(["FL", "XX"]);
    const v = channelsView(p, 0, POS);
    expect(v.unknown).toEqual(["XX"]);
    expect(v.all).toBe(false);
    expect(click(p, "FR").filters[0]?.channels).toEqual(["FL", "FR", "XX"]);
    expect(click(p, "FL").filters[0]?.channels).toBeUndefined();
    expect(removeChannelToken(p, 0, "XX").filters[0]?.channels).toEqual(["FL"]);
    const only = removeChannelToken(f(["XX"]), 0, "XX");
    expect("channels" in (only.filters[0] ?? {})).toBe(false);
  });
  test("null removes the key", () => {
    expect("channels" in (setFilterChannels(f(["FL"]), 0, null).filters[0] ?? {})).toBe(false);
  });
});

describe("parseNumberText", () => {
  test("cases", () => {
    expect(parseNumberText("")).toEqual({ value: null });
    expect(parseNumberText("   ")).toEqual({ value: null });
    expect(parseNumberText("1e3")).toEqual({ value: 1000 });
    expect(parseNumberText("  12 ")).toEqual({ value: 12 });
    expect(parseNumberText("-3.5")).toEqual({ value: -3.5 });
    expect(parseNumberText("abc")).toEqual({ error: "Enter a number" });
    expect(parseNumberText("Infinity")).toEqual({ error: "Enter a number" });
    expect(parseNumberText("1,5")).toEqual({ error: "Enter a number" });
  });
});

describe("deleteBlocker / pickSelection", () => {
  const set = (primary: string, overlay: string): Values => ({
    "eq.presets": { a: {}, b: {}, c: {} },
    "eq.primary": primary,
    "eq.overlay": overlay,
  });
  test("blockers", () => {
    expect(deleteBlocker(set("a", "off"), "b")).toBeNull();
    expect(deleteBlocker(set("a", "off"), "a")).toBe("in use as primary");
    expect(deleteBlocker(set("off", "b"), "b")).toBe("in use as overlay");
    expect(deleteBlocker(set("a", "a"), "a")).toBe("in use as primary and overlay");
  });
  test("selection fallbacks", () => {
    expect(pickSelection(set("a", "b"), "c")).toBe("c");
    expect(pickSelection(set("b", "c"), "gone")).toBe("b");
    expect(pickSelection(set("off", "c"), null)).toBe("c");
    expect(pickSelection(set("zz", "c"), null)).toBe("c");
    expect(pickSelection(set("off", "off"), "gone")).toBe("a");
    expect(pickSelection({ "eq.presets": {} }, "x")).toBeNull();
    expect(pickSelection({}, null)).toBeNull();
  });
});

describe("applyDraftEdit", () => {
  test("writes and removes presets in the table, plain keys directly", () => {
    const base: Values = { "eq.presets": { a: { filters: [] }, b: {} }, "eq.primary": "a" };
    const out = applyDraftEdit(base, {
      set: { "eq.presets.c": { filters: [] }, "eq.primary": "c" },
      unset: ["eq.presets.a"],
    });
    expect(out["eq.presets"]).toEqual({ b: {}, c: { filters: [] } });
    expect(out["eq.primary"]).toBe("c");
    expect(Object.keys((base["eq.presets"] as object) ?? {})).toEqual(["a", "b"]);
  });
});

describe("createEditQueue", () => {
  const edit = (name: string, v: number): DraftEdit => ({
    set: { [`eq.presets.${name}`]: { filters: [{ type: "notch", freq_hz: v }] } },
    unset: [],
  });
  const make = (accept: (n: number) => boolean) => {
    let draft: Values = { "eq.presets": { a: { filters: [] } } };
    const sent: DraftEdit[] = [];
    const queue = createEditQueue(
      async (set, unset) => {
        await Promise.resolve();
        sent.push({ set, unset });
        return accept(sent.length);
      },
      () => draft,
    );
    return { queue, sent, setDraft: (d: Values) => (draft = d) };
  };
  const freqOf = (base: Values) =>
    (
      (base["eq.presets"] as Record<string, { filters: { freq_hz: number }[] }>).a?.filters ?? []
    ).map((f) => f.freq_hz);
  test("a second quick edit builds on the first", async () => {
    const { queue, sent } = make(() => true);
    const seen: number[][] = [];
    const a = queue.run((base) => {
      seen.push(freqOf(base));
      return edit("a", 1);
    });
    const b = queue.run((base) => {
      seen.push(freqOf(base));
      return edit("a", 2);
    });
    expect(await Promise.all([a, b])).toEqual([true, true]);
    expect(seen).toEqual([[], [1]]);
    expect(sent.length).toBe(2);
  });
  test("a refused edit is not carried into the next base", async () => {
    const { queue } = make((n) => n !== 1);
    const seen: number[][] = [];
    const a = queue.run(() => edit("a", 1));
    const b = queue.run((base) => {
      seen.push(freqOf(base));
      return edit("a", 2);
    });
    expect(await Promise.all([a, b])).toEqual([false, true]);
    expect(seen).toEqual([[]]);
  });
  test("null sends nothing", async () => {
    const { queue, sent } = make(() => true);
    expect(await queue.run(() => null)).toBe(false);
    expect(sent.length).toBe(0);
  });
  test("after a drain and before rendered(), the base keeps the last accepted edit", async () => {
    const { queue } = make(() => true);
    await queue.run(() => edit("a", 1));
    const seen: number[][] = [];
    await queue.run((base) => {
      seen.push(freqOf(base));
      return null;
    });
    expect(seen).toEqual([[1]]);
  });
  test("rendered() while a task is in flight keeps the overlay", async () => {
    const { queue } = make(() => true);
    await queue.run(() => edit("a", 1));
    const seen: number[][] = [];
    const slow = queue.run((base) => {
      seen.push(freqOf(base));
      return edit("a", 2);
    });
    queue.rendered();
    const next = queue.run((base) => {
      seen.push(freqOf(base));
      return null;
    });
    await Promise.all([slow, next]);
    expect(seen).toEqual([[1], [2]]);
  });
  test("rendered() while idle: the base is the render again", async () => {
    const { queue, setDraft } = make(() => true);
    await queue.run(() => edit("a", 1));
    setDraft({ "eq.presets": { a: { filters: [{ type: "notch", freq_hz: 9 }] } } });
    queue.rendered();
    const seen: number[][] = [];
    await queue.run((base) => {
      seen.push(freqOf(base));
      return null;
    });
    expect(seen).toEqual([[9]]);
  });
});

describe("stepSize", () => {
  test("maps the modifier matrix: alt fine, shift coarse, both or neither normal", () => {
    expect(stepSize({ altKey: true, shiftKey: false })).toBe("fine");
    expect(stepSize({ altKey: false, shiftKey: true })).toBe("coarse");
    expect(stepSize({ altKey: true, shiftKey: true })).toBe("normal");
    expect(stepSize({ altKey: false, shiftKey: false })).toBe("normal");
  });
});

describe("roundValue", () => {
  test("rounds freq to 4 significant digits, gain to 0.01 dB, Q to 3 significant digits", () => {
    expect(roundValue("freq_hz", 1029.3)).toBe(1029);
    expect(roundValue("freq_hz", 12345)).toBe(12350);
    expect(roundValue("freq_hz", 10.0724)).toBe(10.07);
    expect(roundValue("gain_db", -6.006)).toBe(-6.01);
    expect(roundValue("gain_db", -0.001)).toBe(0);
    expect(Object.is(roundValue("gain_db", -0.001), 0)).toBe(true);
    expect(roundValue("q", 0.7491)).toBe(0.749);
    expect(roundValue("q", 12.34)).toBe(12.3);
  });
});

describe("clampValue", () => {
  test("clamps each field to its limits at both ends", () => {
    expect(clampValue("freq_hz", 5)).toBe(10);
    expect(clampValue("freq_hz", 30000)).toBe(20000);
    expect(clampValue("gain_db", -40)).toBe(-30);
    expect(clampValue("gain_db", 25)).toBe(20);
    expect(clampValue("q", 0.01)).toBe(0.1);
    expect(clampValue("q", 50)).toBe(20);
    expect(clampValue("q", 1)).toBe(1);
  });
});

describe("stepValue", () => {
  test("steps frequency by 2^(1/96), 2^(1/24), 2^(1/3) in both directions", () => {
    expect(stepValue("freq_hz", 1000, 1, "fine")).toBe(1007);
    expect(stepValue("freq_hz", 1000, -1, "fine")).toBe(992.8);
    expect(stepValue("freq_hz", 1000, 1, "normal")).toBe(1029);
    expect(stepValue("freq_hz", 1000, -1, "normal")).toBe(971.5);
    expect(stepValue("freq_hz", 1000, 1, "coarse")).toBe(1260);
    expect(stepValue("freq_hz", 1000, -1, "coarse")).toBe(793.7);
  });
  test("steps gain by 0.01, 0.1, 1 dB in both directions", () => {
    expect(stepValue("gain_db", -6, 1, "fine")).toBe(-5.99);
    expect(stepValue("gain_db", -6, -1, "fine")).toBe(-6.01);
    expect(stepValue("gain_db", -6, 1, "normal")).toBe(-5.9);
    expect(stepValue("gain_db", -6, -1, "normal")).toBe(-6.1);
    expect(stepValue("gain_db", -6, 1, "coarse")).toBe(-5);
    expect(stepValue("gain_db", -6, -1, "coarse")).toBe(-7);
    expect(stepValue("gain_db", 0.1, -1, "normal")).toBe(0);
  });
  test("steps Q by 2^(1/48), 2^(1/12), 2^(1/3) in both directions", () => {
    expect(stepValue("q", 1, 1, "fine")).toBe(1.01);
    expect(stepValue("q", 1, -1, "fine")).toBe(0.986);
    expect(stepValue("q", 1, 1, "normal")).toBe(1.06);
    expect(stepValue("q", 1, -1, "normal")).toBe(0.944);
    expect(stepValue("q", 1, 1, "coarse")).toBe(1.26);
    expect(stepValue("q", 1, -1, "coarse")).toBe(0.794);
  });
  test("moves by one unit of the last kept digit when rounding gives the same value", () => {
    expect(stepValue("q", 0.1, 1, "fine")).toBe(0.101);
    expect(stepValue("freq_hz", 10, 1, "fine")).toBe(10.07);
    expect(stepValue("freq_hz", 100, -1, "fine")).toBeLessThan(100);
    expect(stepValue("freq_hz", 100, -1, "fine")).toBe(99.28);
    expect(stepValue("q", 20, -1, "fine")).toBe(19.7);
    expect(stepValue("q", 1, 1, "fine")).toBeGreaterThan(1);
  });
  test("goes to the limit past it and stays when already at it", () => {
    expect(stepValue("freq_hz", 10, -1, "normal")).toBe(10);
    expect(stepValue("freq_hz", 20000, 1, "normal")).toBe(20000);
    expect(stepValue("freq_hz", 19500, 1, "coarse")).toBe(20000);
    expect(stepValue("gain_db", -30, -1, "fine")).toBe(-30);
    expect(stepValue("gain_db", 20, 1, "coarse")).toBe(20);
    expect(stepValue("gain_db", 19.5, 1, "coarse")).toBe(20);
    expect(stepValue("q", 0.1, -1, "fine")).toBe(0.1);
    expect(stepValue("q", 20, 1, "normal")).toBe(20);
    expect(stepValue("freq_hz", 50000, -1, "fine")).toBe(20000);
    expect(stepValue("gain_db", -50, 1, "fine")).toBe(-30);
  });
  test("starts an absent value from freq 1000, gain 0, Q 1/sqrt(2)", () => {
    expect(stepValue("freq_hz", null, 1, "normal")).toBe(1029);
    expect(stepValue("freq_hz", null, -1, "normal")).toBe(971.5);
    expect(stepValue("gain_db", null, 1, "normal")).toBe(0.1);
    expect(stepValue("gain_db", null, -1, "coarse")).toBe(-1);
    expect(stepValue("q", null, 1, "normal")).toBe(0.749);
    expect(stepValue("q", null, -1, "normal")).toBe(0.667);
  });
});

describe("wheelSteps", () => {
  const ev = (deltaY: number, deltaMode = 0, deltaX = 0) => ({ deltaX, deltaY, deltaMode });
  test("line and page mode give one step per event, wheel up increases", () => {
    expect(wheelSteps(0, ev(-3, 1))).toEqual({ steps: 1, accum: 0 });
    expect(wheelSteps(0, ev(3, 1))).toEqual({ steps: -1, accum: 0 });
    expect(wheelSteps(20, ev(-1, 2))).toEqual({ steps: 1, accum: 20 });
    expect(wheelSteps(0, ev(0, 1))).toEqual({ steps: 0, accum: 0 });
  });
  test("pixel mode accumulates small deltas and keeps the remainder", () => {
    let r = wheelSteps(0, ev(-20));
    expect(r).toEqual({ steps: 0, accum: 20 });
    r = wheelSteps(r.accum, ev(-20));
    expect(r).toEqual({ steps: 0, accum: 40 });
    r = wheelSteps(r.accum, ev(-20));
    expect(r).toEqual({ steps: 1, accum: 10 });
    expect(wheelSteps(0, ev(-120))).toEqual({ steps: 2, accum: 20 });
  });
  test("pixel mode steps down on positive deltas, keeping the remainder", () => {
    expect(wheelSteps(0, ev(120))).toEqual({ steps: -2, accum: -20 });
    expect(wheelSteps(-40, ev(20))).toEqual({ steps: -1, accum: -10 });
  });
  test("falls back to deltaX when deltaY is 0", () => {
    expect(wheelSteps(0, ev(0, 1, -2))).toEqual({ steps: 1, accum: 0 });
    expect(wheelSteps(0, ev(0, 0, 60))).toEqual({ steps: -1, accum: -10 });
    expect(wheelSteps(0, ev(-5, 1, 99))).toEqual({ steps: 1, accum: 0 });
  });
});

describe("FILTER_TYPE_SHORT", () => {
  test("has a distinct label for every filter type", () => {
    expect(Object.keys(FILTER_TYPE_SHORT).sort()).toEqual([...FILTER_TYPES].sort());
    const labels = FILTER_TYPES.map((t) => FILTER_TYPE_SHORT[t]);
    expect(new Set(labels).size).toBe(FILTER_TYPES.length);
    expect(labels).toEqual(["P", "LS", "HS", "LP", "HP", "N", "AP"]);
  });
});

describe("createEditQueue coalescing", () => {
  const freqEdit = (v: number): DraftEdit => ({
    set: { "eq.presets.a": { filters: [{ type: "notch", freq_hz: v }] } },
    unset: [],
  });
  const make = () => {
    const sent: number[] = [];
    const gates: (() => void)[] = [];
    const queue = createEditQueue(
      async (set) => {
        const t = set["eq.presets.a"] as { filters: { freq_hz: number }[] };
        sent.push(t.filters[0]?.freq_hz ?? -1);
        await new Promise<void>((r) => gates.push(r));
        return true;
      },
      () => ({ "eq.presets": { a: { filters: [] } } }),
    );
    const release = async () => {
      await new Promise((r) => setTimeout(r, 0));
      gates.shift()?.();
    };
    return { queue, sent, release };
  };
  const key = { coalesce: "k" };
  test("three keyed tasks behind a running one: only the last runs and all promises resolve with its result", async () => {
    const { queue, sent, release } = make();
    const first = queue.run(() => freqEdit(1));
    await new Promise((r) => setTimeout(r, 0));
    const built: number[] = [];
    const traced = (n: number) => {
      built.push(n);
      return freqEdit(n);
    };
    const a = queue.run(() => traced(2), key);
    const b = queue.run(() => traced(3), key);
    const c = queue.run(() => traced(4), key);
    await release();
    await release();
    expect(await Promise.all([first, a, b, c])).toEqual([true, true, true, true]);
    expect(sent).toEqual([1, 4]);
    expect(built).toEqual([4]);
  });
  test("all replaced promises carry the replacing task's result", async () => {
    const queue = createEditQueue(
      async (set) => (set["eq.presets.a"] as { filters: unknown[] }).filters.length === 1,
      () => ({}),
    );
    const block = queue.run(() => null);
    const a = queue.run(() => ({ set: { "eq.presets.a": { filters: [] } }, unset: [] }), key);
    const b = queue.run(() => freqEdit(1), key);
    expect(await Promise.all([block, a, b])).toEqual([false, true, true]);
  });
  test("a running keyed task is not replaced", async () => {
    const { queue, sent, release } = make();
    const a = queue.run(() => freqEdit(1), key);
    await new Promise((r) => setTimeout(r, 0));
    const b = queue.run(() => freqEdit(2), key);
    await release();
    await release();
    expect(await Promise.all([a, b])).toEqual([true, true]);
    expect(sent).toEqual([1, 2]);
  });
  test("unkeyed tasks are unaffected and order is kept", async () => {
    const { queue, sent, release } = make();
    const p1 = queue.run(() => freqEdit(1));
    const p2 = queue.run(() => freqEdit(2));
    const p3 = queue.run(() => freqEdit(3), key);
    const p4 = queue.run(() => freqEdit(4));
    for (let i = 0; i < 4; i++) await release();
    await Promise.all([p1, p2, p3, p4]);
    expect(sent).toEqual([1, 2, 3, 4]);
  });
  test("different keys do not replace each other", async () => {
    const { queue, sent, release } = make();
    const block = queue.run(() => freqEdit(0));
    const a = queue.run(() => freqEdit(1), { coalesce: "x" });
    const b = queue.run(() => freqEdit(2), { coalesce: "y" });
    for (let i = 0; i < 3; i++) await release();
    await Promise.all([block, a, b]);
    expect(sent).toEqual([0, 1, 2]);
  });
  test("a replacement keeps the waiting task's place in line", async () => {
    const { queue, sent, release } = make();
    const block = queue.run(() => freqEdit(0));
    const a = queue.run(() => freqEdit(1), key);
    const mid = queue.run(() => freqEdit(2));
    const b = queue.run(() => freqEdit(3), key);
    for (let i = 0; i < 3; i++) await release();
    await Promise.all([block, a, mid, b]);
    expect(sent).toEqual([0, 3, 2]);
  });
  test("a keyed task after the key's task started runs as its own", async () => {
    const { queue, sent, release } = make();
    const a = queue.run(() => freqEdit(1), key);
    await release();
    await release();
    await a;
    const b = queue.run(() => freqEdit(2), key);
    await release();
    await release();
    await b;
    expect(sent).toEqual([1, 2]);
  });
});

describe("curvePath", () => {
  const s = { x: (f: number) => f / 3, y: (db: number) => 10 - db };
  test("M then L per point, rounded to 0.1", () => {
    expect(curvePath([10, 20, 30], [0, 1.26, -3.04], s)).toBe("M3.3,10L6.7,8.7L10,13");
  });
  test("a non-finite point splits the path", () => {
    expect(curvePath([3, 6, 9, 12], [0, Number.NaN, 1, 2], s)).toBe("M1,10M3,9L4,8");
  });
  test("empty input", () => {
    expect(curvePath([], [], s)).toBe("");
  });
});

describe("dbTicks", () => {
  test("±12", () => {
    expect(dbTicks(-12, 12)).toEqual([-12, -6, 0, 6, 12]);
  });
  test("−36..+24", () => {
    expect(dbTicks(-36, 24)).toEqual([-36, -30, -24, -18, -12, -6, 0, 6, 12, 18, 24]);
  });
});

describe("preampText", () => {
  test("negative", () => {
    expect(preampText(-3.46, 384000)).toBe("auto-preamp \u22123.5 dB at 384 kHz");
  });
  test("zero and negative zero", () => {
    expect(preampText(0, 384000)).toBe("auto-preamp 0.0 dB at 384 kHz");
    expect(preampText(-0, 384000)).toBe("auto-preamp 0.0 dB at 384 kHz");
  });
  test("fractional rate", () => {
    expect(preampText(-1, 352800)).toBe("auto-preamp \u22121.0 dB at 352.8 kHz");
  });
});

describe("previewLegend", () => {
  const ch = (position: string) => ({ position, magnitude_db: [0] });
  const uni: EqResponse = {
    channels: [ch("FL"), ch("FR")],
    uniform: true,
    preamp_db: 0,
    skipped: [],
  };
  const spec: EqResponse = { ...uni, uniform: false };
  const base = { enabled: true, freqs_hz: [1], preamp_rate_hz: 384000 };
  const cur = (o: Partial<EqCurrentResponse>): EqCurrentResponse => ({
    ...base,
    primary: null,
    overlay: null,
    combined: null,
    ...o,
  });
  const brief = (l: { key: string; label: string; style: string }[]) =>
    l.map((e) => `${e.key}|${e.label}|${e.style}`);
  test("primary only", () => {
    const l = previewLegend(
      cur({ primary: { preset: "hd", response: uni }, combined: uni }),
      "all",
    );
    expect(brief(l)).toEqual(["primary:all|primary hd|dashed", "combined:all|combined|solid"]);
    expect(l.every((e) => e.color === channelColor(0))).toBe(true);
  });
  test("primary and overlay, uniform", () => {
    const l = previewLegend(
      cur({
        primary: { preset: "a", response: uni },
        overlay: { preset: "b", response: uni },
        combined: uni,
      }),
      "all",
    );
    expect(brief(l)).toEqual([
      "primary:all|primary a|dashed",
      "overlay:all|overlay b|dotted",
      "combined:all|combined|solid",
    ]);
  });
  test("channel-specific in All lists the channels", () => {
    const l = previewLegend(
      cur({ primary: { preset: "a", response: spec }, combined: spec }),
      "all",
    );
    expect(brief(l)).toEqual(["combined:FL|FL|solid", "combined:FR|FR|solid"]);
    expect(l.map((e) => e.color)).toEqual([channelColor(0), channelColor(1)]);
  });
  test("single-channel view: three parts in the channel color", () => {
    const l = previewLegend(
      cur({
        primary: { preset: "a", response: spec },
        overlay: { preset: "b", response: uni },
        combined: spec,
      }),
      "FR",
    );
    expect(brief(l)).toEqual([
      "primary:FR|primary a|dashed",
      "overlay:FR|overlay b|dotted",
      "combined:FR|combined|solid",
    ]);
    expect(l.every((e) => e.color === channelColor(1))).toBe(true);
  });
  test("combined null is empty", () => {
    expect(previewLegend(cur({}), "all")).toEqual([]);
  });
  test("keys match previewCurves", () => {
    const c = cur({
      primary: { preset: "a", response: uni },
      overlay: { preset: "b", response: uni },
      combined: uni,
    });
    for (const view of ["all", "FL"])
      expect(previewLegend(c, view).map((e) => e.key)).toEqual(
        previewCurves(c, view).map((x) => x.key),
      );
  });
});

describe("fallbackView", () => {
  test("keeps all and present positions", () => {
    expect(fallbackView("all", ["FL"])).toBe("all");
    expect(fallbackView("FR", ["FL", "FR"])).toBe("FR");
  });
  test("falls back to all when gone", () => {
    expect(fallbackView("FC", ["FL", "FR"])).toBe("all");
  });
});

const SCALES = (() => {
  const width = 1000;
  const height = 400;
  const lo = -30;
  const hi = 20;
  return {
    width,
    height,
    x: (f: number) => xOfFreq(f, width),
    y: (db: number) => yOfDb(db, lo, hi, height),
    freq: (x: number) => freqOfX(x, width),
    db: (y: number) => dbOfY(y, lo, hi, height),
  };
})();

describe("isClick", () => {
  test("under 3 px Euclidean", () => {
    expect(HANDLE_CLICK_PX).toBe(3);
    expect(isClick(0, 0)).toBe(true);
    expect(isClick(2, 2)).toBe(true);
    expect(isClick(2.9, 0)).toBe(true);
    expect(isClick(3, 0)).toBe(false);
    expect(isClick(0, -3)).toBe(false);
  });
});

describe("bandHandles", () => {
  const pos = ["FL", "FR"];
  const none = new Set<number>();
  test("position by type", () => {
    const p: PresetValue = {
      description: null,
      filters: [
        { type: "peaking", freq_hz: 100, gain_db: 3 },
        { type: "low-shelf", freq_hz: 200, gain_db: -2 },
        { type: "high-shelf", freq_hz: 300, gain_db: 1.5 },
        { type: "low-pass", freq_hz: 400, gain_db: 5 },
        { type: "high-pass", freq_hz: 500 },
        { type: "notch", freq_hz: 600 },
        { type: "all-pass", freq_hz: 700 },
      ],
    };
    const h = bandHandles(p, "all", pos, none);
    expect(h.map((x) => [x.index, x.freq, x.db, x.gain])).toEqual([
      [0, 100, 3, true],
      [1, 200, -2, true],
      [2, 300, 1.5, true],
      [3, 400, 0, false],
      [4, 500, 0, false],
      [5, 600, 0, false],
      [6, 700, 0, false],
    ]);
  });
  test("absent or non-finite freq has no handle, indexes preserved", () => {
    const p: PresetValue = {
      description: null,
      filters: [
        { type: "peaking", gain_db: 1 },
        { type: "peaking", freq_hz: "x", gain_db: 1 },
        { type: "peaking", freq_hz: Number.NaN, gain_db: 1 },
        { type: "peaking", freq_hz: Number.POSITIVE_INFINITY },
        { type: "peaking", freq_hz: 1000, gain_db: 1 },
      ],
    };
    expect(bandHandles(p, "all", pos, none).map((x) => x.index)).toEqual([4]);
  });
  test("gain type with absent or non-finite gain sits at 0 dB", () => {
    const p: PresetValue = {
      description: null,
      filters: [
        { type: "peaking", freq_hz: 100 },
        { type: "low-shelf", freq_hz: 100, gain_db: Number.NaN },
        { type: "high-shelf", freq_hz: 100, gain_db: "3" },
      ],
    };
    expect(bandHandles(p, "all", pos, none).map((x) => x.db)).toEqual([0, 0, 0]);
  });
  test("visibility", () => {
    const f = (channels?: FilterValue[string]): FilterValue => {
      const x: FilterValue = { type: "peaking", freq_hz: 100, gain_db: 1 };
      if (channels !== undefined) x.channels = channels;
      return x;
    };
    const p: PresetValue = {
      description: null,
      filters: [f(), f(["FL"]), f(["FR"]), f(["FL", "FR"]), f(["XX"]), f("FL")],
    };
    expect(bandHandles(p, "all", pos, none).map((x) => x.index)).toEqual([0, 1, 2, 3, 4, 5]);
    expect(bandHandles(p, "FL", pos, none).map((x) => x.index)).toEqual([0, 1, 3, 5]);
    expect(bandHandles(p, "FR", pos, none).map((x) => x.index)).toEqual([0, 2, 3, 5]);
  });
  test("colour", () => {
    const f = (channels?: FilterValue[string]): FilterValue => {
      const x: FilterValue = { type: "peaking", freq_hz: 100 };
      if (channels !== undefined) x.channels = channels;
      return x;
    };
    const p: PresetValue = {
      description: null,
      filters: [f(), f(["FR"]), f(["FL", "FR"]), f(["XX"]), f([]), f("FR")],
    };
    expect(bandHandles(p, "all", pos, none).map((x) => x.color)).toEqual([
      null,
      positionColor(pos, "FR"),
      null,
      null,
      null,
      null,
    ]);
  });
  test("hollow from the skipped set", () => {
    const p: PresetValue = {
      description: null,
      filters: [
        { type: "peaking", freq_hz: 100 },
        { type: "peaking", freq_hz: 200 },
      ],
    };
    expect(bandHandles(p, "all", pos, new Set([1])).map((x) => x.hollow)).toEqual([false, true]);
  });
});

describe("skippedIndexes", () => {
  test("only the named preset's filters", () => {
    const paths = [
      "eq.presets.a.filters[1]",
      "eq.presets.ab.filters[2]",
      "eq.presets.a.filters[10]",
      "eq.presets.b.filters[3]",
    ];
    expect([...skippedIndexes(paths, "a")].sort((x, y) => x - y)).toEqual([1, 10]);
    expect([...skippedIndexes(paths, "ab")]).toEqual([2]);
  });
  test("malformed paths ignored", () => {
    const paths = [
      "eq.presets.a.filters[]",
      "eq.presets.a.filters[x]",
      "eq.presets.a.filters[1",
      "eq.presets.a.filters[1].q",
      "eq.presets.a",
      "",
    ];
    expect(skippedIndexes(paths, "a").size).toBe(0);
  });
});

describe("handlePoint", () => {
  test("inside", () => {
    const p = handlePoint({ freq: 1000, db: 5 }, SCALES);
    expect(p.x).toBeCloseTo(SCALES.x(1000), 9);
    expect(p.y).toBeCloseTo(SCALES.y(5), 9);
  });
  test("clamped onto each edge", () => {
    expect(handlePoint({ freq: 1000, db: 50 }, SCALES).y).toBe(0);
    expect(handlePoint({ freq: 1000, db: -50 }, SCALES).y).toBe(400);
    expect(handlePoint({ freq: 5, db: 0 }, SCALES).x).toBe(0);
    expect(handlePoint({ freq: 30000, db: 0 }, SCALES).x).toBe(1000);
  });
});

describe("dragValues", () => {
  const at = (f: number, db: number) => ({ x: SCALES.x(f), y: SCALES.y(db) });
  test("offset applied", () => {
    const o = { dx: 10, dy: -5 };
    const p = { x: SCALES.x(1000) + 10, y: SCALES.y(3) - 5 };
    const v = dragValues(p, o, true, SCALES);
    expect(v.freq_hz).toBe(1000);
    expect(v.gain_db).toBe(3);
  });
  test("clamps at all limits", () => {
    const o = { dx: 0, dy: 0 };
    expect(dragValues({ x: -50, y: 0 }, o, true, SCALES).freq_hz).toBe(10);
    expect(dragValues({ x: 5000, y: 0 }, o, true, SCALES).freq_hz).toBe(20000);
    expect(dragValues({ x: 0, y: -999 }, o, true, SCALES).gain_db).toBe(20);
    expect(dragValues({ x: 0, y: 9999 }, o, true, SCALES).gain_db).toBe(-30);
  });
  test("rounds", () => {
    const v = dragValues(at(1234.5678, 1.23456), { dx: 0, dy: 0 }, true, SCALES);
    expect(v.freq_hz).toBe(1235);
    expect(v.gain_db).toBe(1.23);
  });
  test("no gain_db without gain", () => {
    const v = dragValues(at(1000, 3), { dx: 0, dy: 0 }, false, SCALES);
    expect("gain_db" in v).toBe(false);
    expect(v.freq_hz).toBe(1000);
  });
});

describe("setFilterValues", () => {
  const p: PresetValue = {
    description: "d",
    filters: [
      { type: "peaking", freq_hz: 100, gain_db: 1, extra: true },
      { type: "peaking", freq_hz: 200, gain_db: 2 },
    ],
  };
  test("sets several fields, keeps the rest", () => {
    const n = setFilterValues(p, 0, { freq_hz: 500, gain_db: -3 });
    expect(n.filters[0]).toEqual({ type: "peaking", freq_hz: 500, gain_db: -3, extra: true });
    expect(n.filters[1]).toEqual(p.filters[1] as FilterValue);
    expect(n.description).toBe("d");
  });
  test("does not mutate", () => {
    setFilterValues(p, 0, { freq_hz: 500, gain_db: -3 });
    expect(p.filters[0]).toEqual({ type: "peaking", freq_hz: 100, gain_db: 1, extra: true });
  });
});

describe("addFilterAt", () => {
  const p: PresetValue = { description: null, filters: [{ type: "notch", freq_hz: 50 }] };
  test("all view", () => {
    const r = addFilterAt(p, 1234.5678, 1.23456, "all");
    if ("refused" in r) throw new Error("refused");
    expect(r.index).toBe(1);
    expect(r.next.filters[1]).toEqual({
      type: "peaking",
      freq_hz: 1235,
      gain_db: 1.23,
      q: roundValue("q", Math.SQRT1_2),
    });
    expect("channels" in (r.next.filters[1] as FilterValue)).toBe(false);
  });
  test("clamps", () => {
    const r = addFilterAt(p, 5, 99, "all");
    if ("refused" in r) throw new Error("refused");
    expect(r.next.filters[1]).toMatchObject({ freq_hz: 10, gain_db: 20 });
  });
  test("single view writes channels", () => {
    const r = addFilterAt(p, 1000, 0, "FL");
    if ("refused" in r) throw new Error("refused");
    expect((r.next.filters[1] as FilterValue).channels).toEqual(["FL"]);
  });
  test("refused at the limit", () => {
    const full: PresetValue = {
      description: null,
      filters: Array.from({ length: 32 }, () => ({ type: "peaking", freq_hz: 100 })),
    };
    expect(addFilterAt(full, 1000, 0, "all")).toEqual({
      refused: addFilterRefusal(full) as string,
    });
  });
  test("does not mutate", () => {
    addFilterAt(p, 1000, 0, "FL");
    expect(p.filters.length).toBe(1);
  });
});

describe("nudge", () => {
  const f: FilterValue = { type: "peaking", freq_hz: 1000, gain_db: 3 };
  const mods = [
    { altKey: false, shiftKey: false },
    { altKey: true, shiftKey: false },
    { altKey: false, shiftKey: true },
  ];
  test("arrows match stepValue", () => {
    for (const m of mods) {
      const s = stepSize(m);
      expect(nudge(f, "ArrowLeft", m)).toEqual({
        field: "freq_hz",
        value: stepValue("freq_hz", 1000, -1, s),
      });
      expect(nudge(f, "ArrowRight", m)).toEqual({
        field: "freq_hz",
        value: stepValue("freq_hz", 1000, 1, s),
      });
      expect(nudge(f, "ArrowUp", m)).toEqual({
        field: "gain_db",
        value: stepValue("gain_db", 3, 1, s),
      });
      expect(nudge(f, "ArrowDown", m)).toEqual({
        field: "gain_db",
        value: stepValue("gain_db", 3, -1, s),
      });
    }
  });
  test("vertical keys null without gain", () => {
    const n: FilterValue = { type: "notch", freq_hz: 1000 };
    expect(nudge(n, "ArrowUp", mods[0] as (typeof mods)[number])).toBeNull();
    expect(nudge(n, "ArrowDown", mods[0] as (typeof mods)[number])).toBeNull();
    expect(nudge(n, "ArrowRight", mods[0] as (typeof mods)[number])?.field).toBe("freq_hz");
  });
  test("other keys null", () => {
    expect(nudge(f, "a", mods[0] as (typeof mods)[number])).toBeNull();
    expect(nudge(f, "Delete", mods[0] as (typeof mods)[number])).toBeNull();
  });
  test("absent values start from the step default", () => {
    const m = mods[0] as (typeof mods)[number];
    expect(nudge({ type: "peaking" }, "ArrowRight", m)?.value).toBe(
      stepValue("freq_hz", null, 1, "normal"),
    );
    expect(nudge({ type: "peaking" }, "ArrowUp", m)?.value).toBe(
      stepValue("gain_db", null, 1, "normal"),
    );
  });
});

describe("isTypingTarget", () => {
  test("text-entry elements", () => {
    expect(isTypingTarget({ tagName: "INPUT" })).toBe(true);
    expect(isTypingTarget({ tagName: "TEXTAREA" })).toBe(true);
    expect(isTypingTarget({ tagName: "SELECT" })).toBe(true);
    expect(isTypingTarget({ tagName: "DIV", isContentEditable: true })).toBe(true);
  });
  test("others", () => {
    expect(isTypingTarget({ tagName: "BUTTON" })).toBe(false);
    expect(isTypingTarget({ tagName: "DIV" })).toBe(false);
    expect(isTypingTarget({ tagName: "circle" })).toBe(false);
    expect(isTypingTarget(null)).toBe(false);
  });
});

describe("popoverPlacement", () => {
  const box = { w: 500, h: 300 };
  const size = { w: 100, h: 80 };
  test("right when it fits, centred vertically", () => {
    expect(popoverPlacement({ x: 100, y: 150 }, size, box, 10)).toEqual({ left: 110, top: 110 });
  });
  test("left when right overflows", () => {
    expect(popoverPlacement({ x: 450, y: 150 }, size, box, 10)).toEqual({ left: 340, top: 110 });
  });
  test("clamped when neither fits", () => {
    expect(popoverPlacement({ x: 150, y: 150 }, { w: 400, h: 80 }, box, 10)).toEqual({
      left: 100,
      top: 110,
    });
    expect(popoverPlacement({ x: 250, y: 150 }, { w: 400, h: 80 }, box, 10).left).toBe(100);
  });
  test("vertical clamping", () => {
    expect(popoverPlacement({ x: 100, y: 10 }, size, box, 10).top).toBe(0);
    expect(popoverPlacement({ x: 100, y: 295 }, size, box, 10).top).toBe(220);
  });
  test("a popover capped at the box width fits flush", () => {
    const narrow = { w: 250, h: 300 };
    const w = popoverWidth(260, narrow.w);
    expect(w).toBe(250);
    const at = popoverPlacement({ x: 120, y: 100 }, { w, h: 80 }, narrow, 10);
    expect(at.left).toBe(0);
    expect(at.left + w).toBeLessThanOrEqual(narrow.w);
    expect(popoverWidth(260, 400)).toBe(260);
  });
  test("larger than the box gives 0", () => {
    expect(popoverPlacement({ x: 100, y: 100 }, { w: 600, h: 400 }, box, 10)).toEqual({
      left: 0,
      top: 0,
    });
  });
});

describe("handleLabel", () => {
  test("all values", () => {
    expect(handleLabel({ type: "peaking", freq_hz: 1000, gain_db: 3, q: 0.5 }, 2)).toBe(
      "Band 3: peaking, 1000 Hz, +3 dB, Q 0.5",
    );
  });
  test("negative gain uses U+2212", () => {
    expect(handleLabel({ type: "low-shelf", freq_hz: 80, gain_db: -2.5 }, 0)).toBe(
      "Band 1: low-shelf, 80 Hz, \u22122.5 dB",
    );
  });
  test("notch has no gain part", () => {
    expect(handleLabel({ type: "notch", freq_hz: 50, q: 10 }, 0)).toBe(
      "Band 1: notch, 50 Hz, Q 10",
    );
  });
  test("absent q omitted", () => {
    expect(handleLabel({ type: "peaking", freq_hz: 1000, gain_db: 0 }, 0)).toBe(
      "Band 1: peaking, 1000 Hz, +0 dB",
    );
  });
});

describe("withValues", () => {
  const f = { type: "peaking", freq_hz: 1000, gain_db: 3, q: 1 };
  test("no override leaves the draft's filter", () => {
    expect(withValues(f, null)).toBe(f);
  });
  test("override fields win, others stay", () => {
    expect(withValues(f, { q: 2, freq_hz: 900 })).toEqual({
      type: "peaking",
      freq_hz: 900,
      gain_db: 3,
      q: 2,
    });
  });
  test("a nudge starts from the override value", () => {
    const r = nudge(withValues(f, { freq_hz: 1100 }), "ArrowRight", {
      altKey: false,
      shiftKey: false,
    });
    expect(r?.field).toBe("freq_hz");
    expect(r?.value).toBe(stepValue("freq_hz", 1100, 1, "normal"));
  });
});

describe("import helpers", () => {
  test("importedPreset drops null keys and keeps set ones", () => {
    const v = importedPreset(
      {
        filters: [
          { type: "peaking", freq_hz: 100, gain_db: -2, q: 1.5, channels: ["FL"] },
          { type: "low-pass", freq_hz: 5000, gain_db: null, q: null, channels: null },
          { type: "high-pass", freq_hz: 20 },
        ],
      },
      "",
    );
    expect(v.filters).toEqual([
      { type: "peaking", freq_hz: 100, gain_db: -2, q: 1.5, channels: ["FL"] },
      { type: "low-pass", freq_hz: 5000 },
      { type: "high-pass", freq_hz: 20 },
    ]);
  });
  test("importedPreset keeps a zero gain", () => {
    const v = importedPreset({ filters: [{ type: "peaking", freq_hz: 1, gain_db: 0 }] }, "");
    expect(v.filters[0]).toEqual({ type: "peaking", freq_hz: 1, gain_db: 0 });
  });
  test("importedPreset description: newlines become spaces, trimmed, empty is null", () => {
    expect(importedPreset({ filters: [] }, "  a\nb\r\nc ").description).toBe("a b c");
    expect(importedPreset({ filters: [] }, "").description).toBeNull();
    expect(importedPreset({ filters: [] }, " \n ").description).toBeNull();
  });
  test("importTarget", () => {
    expect(importTarget("hd600", ["a"])).toEqual({ problem: null, replace: false });
    expect(importTarget("a", ["a", "b"])).toEqual({ problem: null, replace: true });
    expect(importTarget("off", ["off"])).toEqual({ problem: "“off” is reserved.", replace: false });
    expect(importTarget("a b", ["a b"]).replace).toBe(false);
    expect(importTarget("a b", []).problem).not.toBeNull();
    expect(importTarget("x".repeat(33), []).problem).toBe("At most 32 characters.");
    expect(importTarget("", [])).toEqual({ problem: "Enter a name.", replace: false });
  });
  test("preampNote", () => {
    expect(preampNote([])).toBeNull();
    expect(preampNote([{ line: 1, gain_db: -6.1, channels: null }])).toBe("\u22126.1 dB");
    expect(
      preampNote([
        { line: 1, gain_db: -3.3, channels: ["FL"] },
        { line: 2, gain_db: -2.75, channels: ["FR"] },
      ]),
    ).toBe("\u22123.3 dB on FL, \u22122.75 dB on FR");
    expect(preampNote([{ line: 1, gain_db: 2, channels: null }])).toBe("2 dB");
    expect(preampNote([{ line: 1, gain_db: 0, channels: null }])).toBe("0 dB");
    expect(preampNote([{ line: 1, gain_db: -0, channels: null }])).toBe("0 dB");
  });
  test("lineText", () => {
    expect(lineText({ line: 3, message: '"Include" is not supported' })).toBe(
      'Line 3: "Include" is not supported',
    );
  });
});

// ---- graphical presets ----------------------------------------------------------------------

const SHELF3: EqLayout = {
  layout: 5,
  name: "5",
  bands: [
    { type: "low-shelf", freq_hz: 80, q: 0.7823 },
    { type: "peaking", freq_hz: 887, q: 0.5601 },
    { type: "high-shelf", freq_hz: 10000, q: 0.7641 },
  ],
};
const TEN_Q = 1.9012345678901;
const TEN_FREQS = [31.5, 63, 125, 250, 500, 1000, 2000, 4000, 8000, 16000];
const TEN: EqLayout = {
  layout: 10,
  name: "10",
  bands: TEN_FREQS.map((freq_hz) => ({ type: "peaking", freq_hz, q: TEN_Q })),
};
const WINAMP: EqLayout = {
  layout: "10_winamp",
  name: "10_winamp",
  bands: [
    { type: "peaking", freq_hz: 70, q: 1.63 },
    { type: "peaking", freq_hz: 180, q: 1.322 },
  ],
};
const LAYOUTS = [SHELF3, TEN, WINAMP];

const graphical = (g: number | string, filters: FilterValue[]): PresetValue => ({
  description: null,
  graphical: g,
  filters,
});

describe("layoutOf", () => {
  test("matches by name, numbers and their strings alike", () => {
    expect(layoutOf(LAYOUTS, 5)).toBe(SHELF3);
    expect(layoutOf(LAYOUTS, "5")).toBe(SHELF3);
    expect(layoutOf(LAYOUTS, 10)).toBe(TEN);
    expect(layoutOf(LAYOUTS, "10_winamp")).toBe(WINAMP);
  });
  test("null for an unknown layout or none", () => {
    expect(layoutOf(LAYOUTS, 9)).toBeNull();
    expect(layoutOf(LAYOUTS, undefined)).toBeNull();
  });
});

describe("bandLabel / bandTag", () => {
  test("below 1 kHz up to 3 significant digits", () => {
    expect(bandLabel(20)).toBe("20");
    expect(bandLabel(25)).toBe("25");
    expect(bandLabel(31.5)).toBe("31.5");
    expect(bandLabel(100)).toBe("100");
    expect(bandLabel(887)).toBe("887");
  });
  test("from 1 kHz in k with up to 3 significant digits", () => {
    expect(bandLabel(1000)).toBe("1k");
    expect(bandLabel(1250)).toBe("1.25k");
    expect(bandLabel(1530)).toBe("1.53k");
    expect(bandLabel(2656)).toBe("2.66k");
    expect(bandLabel(4607)).toBe("4.61k");
    expect(bandLabel(10000)).toBe("10k");
    expect(bandLabel(12500)).toBe("12.5k");
    expect(bandLabel(16000)).toBe("16k");
    expect(bandLabel(20000)).toBe("20k");
  });
  test("tags shelves only", () => {
    expect(bandTag("low-shelf")).toBe("LS");
    expect(bandTag("high-shelf")).toBe("HS");
    expect(bandTag("peaking")).toBeNull();
  });
});

describe("graphicBands", () => {
  test("a complete preset", () => {
    const p = graphical(5, [
      { type: "low-shelf", freq_hz: 80, gain_db: 2, q: 0.7823 },
      { type: "peaking", freq_hz: 887, gain_db: -3.5, q: 0.5601 },
      { type: "high-shelf", freq_hz: 10000, gain_db: 1, q: 0.7641 },
    ]);
    expect(graphicBands(p, SHELF3)).toEqual([
      { type: "low-shelf", freq_hz: 80, q: 0.7823, gain_db: 2, shown: 2, outside: false },
      { type: "peaking", freq_hz: 887, q: 0.5601, gain_db: -3.5, shown: -3.5, outside: false },
      { type: "high-shelf", freq_hz: 10000, q: 0.7641, gain_db: 1, shown: 1, outside: false },
    ]);
  });
  test("omitted bands are 0 dB and an omitted q is the band's", () => {
    const p = graphical(5, [{ type: "peaking", freq_hz: 887, gain_db: 3 }]);
    expect(graphicBands(p, SHELF3)?.map((b) => b.gain_db)).toEqual([0, 3, 0]);
    expect(graphicBands(p, SHELF3)?.[1]?.q).toBe(0.5601);
  });
  test("the order of the filters does not matter", () => {
    const p = graphical(10, [
      { type: "peaking", freq_hz: 16000, gain_db: -1 },
      { type: "peaking", freq_hz: 31.5, gain_db: 4, q: TEN_Q },
    ]);
    expect(graphicBands(p, TEN)?.map((b) => b.gain_db)).toEqual([4, 0, 0, 0, 0, 0, 0, 0, 0, -1]);
  });
  test("a gain beyond the window is shown at its end, the window's ends are inside", () => {
    const bands = graphicBands(
      graphical(5, [
        { type: "low-shelf", freq_hz: 80, gain_db: -20 },
        { type: "peaking", freq_hz: 887, gain_db: 12 },
        { type: "high-shelf", freq_hz: 10000, gain_db: 12.01 },
      ]),
      SHELF3,
    );
    expect(bands?.map((b) => [b.gain_db, b.shown, b.outside])).toEqual([
      [-20, -GRAPHIC_WINDOW_DB, true],
      [12, 12, false],
      [12.01, 12, true],
    ]);
  });
  test("broken presets are null", () => {
    const broken: FilterValue[][] = [
      [{ type: "high-shelf", freq_hz: 1000, gain_db: 1 }],
      [{ type: "peaking", freq_hz: 1000.0001, gain_db: 1 }],
      [{ type: "peaking", freq_hz: 1000, gain_db: 1, q: TEN_Q + 1e-5 }],
      [{ type: "peaking", freq_hz: 1000, gain_db: 1, channels: ["FL"] }],
      [
        { type: "peaking", freq_hz: 1000, gain_db: 1 },
        { type: "peaking", freq_hz: 1000, gain_db: 2, q: TEN_Q },
      ],
      [{ type: "peaking", freq_hz: 1000 }],
      [{ type: "peaking", freq_hz: 1000, gain_db: "1" }],
      [5 as unknown as FilterValue],
    ];
    for (const filters of broken) expect(graphicBands(graphical(10, filters), TEN)).toBeNull();
  });
});

describe("setBandGain", () => {
  const sparse: PresetValue = {
    description: "tone",
    graphical: "5",
    filters: [{ note: "keep", gain_db: -20, freq_hz: 10000, type: "high-shelf" }],
  };
  test("writes every band in layout order with the exact q, keeping the other gains", () => {
    const next = setBandGain(sparse, SHELF3, 1, 3.456);
    expect(next).toEqual({
      description: "tone",
      graphical: "5",
      filters: [
        { type: "low-shelf", freq_hz: 80, gain_db: 0, q: 0.7823 },
        { type: "peaking", freq_hz: 887, gain_db: 3.46, q: 0.5601 },
        { type: "high-shelf", freq_hz: 10000, gain_db: -20, q: 0.7641, note: "keep" },
      ],
    });
    expect(next.filters.map((f) => Object.keys(f))).toEqual([
      ["type", "freq_hz", "gain_db", "q"],
      ["type", "freq_hz", "gain_db", "q"],
      ["type", "freq_hz", "gain_db", "q", "note"],
    ]);
    expect(sparse.filters).toEqual([
      { note: "keep", gain_db: -20, freq_hz: 10000, type: "high-shelf" },
    ]);
  });
  test("clamps to the config limits", () => {
    expect(setBandGain(sparse, SHELF3, 0, 50).filters[0]?.gain_db).toBe(20);
    expect(setBandGain(sparse, SHELF3, 0, -50).filters[0]?.gain_db).toBe(-30);
  });
  test("keeps a numbered graphical and the exact non-round q", () => {
    const next = setBandGain(graphical(10, []), TEN, 9, -1);
    expect(next.graphical).toBe(10);
    expect(next.filters.map((f) => f.q)).toEqual(TEN_FREQS.map(() => TEN_Q));
    expect(next.filters.map((f) => f.freq_hz)).toEqual(TEN_FREQS);
    expect(next.filters.map((f) => f.gain_db)).toEqual([0, 0, 0, 0, 0, 0, 0, 0, 0, -1]);
  });
});

describe("stepBandGain", () => {
  test("steps 0.01, 0.1, 1 dB inside the window", () => {
    expect(stepBandGain(0, 1, "normal")).toBe(0.1);
    expect(stepBandGain(0, -1, "normal")).toBe(-0.1);
    expect(stepBandGain(0, 1, "fine")).toBe(0.01);
    expect(stepBandGain(0, 1, "coarse")).toBe(1);
  });
  test("stops at the window's ends", () => {
    expect(stepBandGain(11.95, 1, "coarse")).toBe(12);
    expect(stepBandGain(12, 1, "normal")).toBeNull();
    expect(stepBandGain(-12, -1, "fine")).toBeNull();
  });
  test("from outside the window, toward it moves the real value, away does nothing", () => {
    expect(stepBandGain(-20, 1, "normal")).toBe(-19.9);
    expect(stepBandGain(-20, -1, "normal")).toBeNull();
    expect(stepBandGain(15, -1, "coarse")).toBe(14);
    expect(stepBandGain(15, 1, "fine")).toBeNull();
  });
  test("values beyond the config limits step back within them", () => {
    expect(stepBandGain(25, -1, "normal")).toBe(20);
    expect(stepBandGain(25, 1, "normal")).toBeNull();
    expect(stepBandGain(-35, 1, "normal")).toBe(-30);
    expect(stepBandGain(-35, -1, "normal")).toBeNull();
  });
});

describe("gainAtFraction / fractionOfGain", () => {
  test("maps the ends and the middle", () => {
    expect(gainAtFraction(0)).toBe(-12);
    expect(gainAtFraction(1)).toBe(12);
    expect(gainAtFraction(0.5)).toBe(0);
    expect(fractionOfGain(-12)).toBe(0);
    expect(fractionOfGain(12)).toBe(1);
    expect(fractionOfGain(0)).toBe(0.5);
    expect(fractionOfGain(6)).toBe(0.75);
  });
  test("rounds to 0.1 dB", () => {
    expect(gainAtFraction(0.52)).toBe(0.5);
    expect(gainAtFraction(0.123)).toBe(-9);
    expect(gainAtFraction(0.9)).toBe(9.6);
  });
  test("clamps fractions outside 0..1", () => {
    expect(gainAtFraction(-0.5)).toBe(-12);
    expect(gainAtFraction(1.5)).toBe(12);
  });
});

describe("convertToParametric", () => {
  const p: PresetValue = {
    description: "tone",
    graphical: 10,
    filters: [
      { type: "peaking", freq_hz: 1000, gain_db: 3 },
      { type: "peaking", freq_hz: 63, gain_db: -2, q: TEN_Q, note: "x" },
      { type: "peaking", freq_hz: 1234, gain_db: 1 },
      { type: "peaking", freq_hz: 2000, gain_db: 1, channels: ["FL"] },
    ],
  };
  test("drops graphical and fills a band's missing q exactly", () => {
    const next = convertToParametric(p, TEN);
    expect("graphical" in next).toBe(false);
    expect(next.description).toBe("tone");
    expect(next.filters).toEqual([
      { type: "peaking", freq_hz: 1000, gain_db: 3, q: TEN_Q },
      { type: "peaking", freq_hz: 63, gain_db: -2, q: TEN_Q, note: "x" },
      { type: "peaking", freq_hz: 1234, gain_db: 1 },
      { type: "peaking", freq_hz: 2000, gain_db: 1, channels: ["FL"] },
    ]);
  });
  test("without a layout only drops graphical", () => {
    const next = convertToParametric(p, null);
    expect("graphical" in next).toBe(false);
    expect(next.filters).toEqual(p.filters);
  });
});

describe("newGraphicalPreset", () => {
  test("every band at 0 dB in layout order with the exact q", () => {
    const p = newGraphicalPreset(TEN, null);
    expect(p.graphical).toBe(10);
    expect(p.description).toBeNull();
    expect(p.filters).toEqual(
      TEN_FREQS.map((freq_hz) => ({ type: "peaking", freq_hz, gain_db: 0, q: TEN_Q })),
    );
    expect(Object.keys(p.filters[0] ?? {})).toEqual(["type", "freq_hz", "gain_db", "q"]);
  });
  test("a vendor layout is written as its string; the description is kept", () => {
    const p = newGraphicalPreset(WINAMP, "tone");
    expect(p.graphical).toBe("10_winamp");
    expect(p.description).toBe("tone");
    expect(p.filters).toHaveLength(2);
  });
});
