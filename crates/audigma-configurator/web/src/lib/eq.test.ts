import { describe, expect, test } from "bun:test";
import type { EqCurrentResponse, EqResponse } from "../generated/types";
import type { Values } from "./catalog";
import {
  addFilter,
  addFilterRefusal,
  applyDraftEdit,
  type Curve,
  channelColor,
  channelsView,
  createEditQueue,
  type DraftEdit,
  dbOfY,
  dbRange,
  deleteBlocker,
  EQ_FREQ_MAX,
  EQ_FREQ_MIN,
  EQ_PALETTE,
  errorsUnder,
  type FilterValue,
  FREQ_TICKS,
  freqLabel,
  freqOfX,
  hasGain,
  parseNumberText,
  pickSelection,
  positionColor,
  positionsOf,
  presetCurves,
  presetNameProblem,
  presetNames,
  presetTable,
  presetValue,
  previewCurves,
  removeChannelToken,
  removeFilter,
  renameEdit,
  setAsButtons,
  setDescription,
  setFilterChannels,
  setFilterNumber,
  setFilterType,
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
    expect(v.toggles.every((t) => t.checked && t.disabled === null)).toBe(true);
    expect(v.unknown).toEqual([]);
  });
  test("unchecking from all lists the others", () => {
    expect(click(f(), "FR").filters[0]?.channels).toEqual(["FL", "FC"]);
  });
  test("checking the last missing one returns to absent", () => {
    const p = click(f(["FL", "FC"]), "FR");
    expect("channels" in (p.filters[0] ?? {})).toBe(false);
  });
  test("checking adds in position order", () => {
    expect(click(f(["FC"]), "FL").filters[0]?.channels).toEqual(["FL", "FC"]);
  });
  test("the last checked cannot be unchecked", () => {
    const t = channelsView(f(["FL"]), 0, POS).toggles;
    expect(typeof t[0]?.disabled).toBe("string");
    expect(t[1]?.disabled).toBeNull();
  });
  test("unknown tokens stay until removed", () => {
    const p = f(["FL", "XX"]);
    const v = channelsView(p, 0, POS);
    expect(v.unknown).toEqual(["XX"]);
    expect(v.all).toBe(false);
    expect(click(p, "FR").filters[0]?.channels).toEqual(["FL", "FR", "XX"]);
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
