import { describe, expect, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";
import type { EqFilterType, EqLayout, GraphicLayout } from "../generated/types";
import type { Values } from "../lib/catalog";
import { type EditQueue, newGraphicalPreset, presetNameProblem, presetTable } from "../lib/eq";
import {
  createEdit,
  layoutDescription,
  layoutSummary,
  NewPresetDialog,
  newPresetTable,
  suggestedName,
} from "./EqNewPreset";

/** A layout with `freqs` as bands; shelves at the ends when `shelves`. */
function layout(name: string, value: GraphicLayout, freqs: number[], shelves = false): EqLayout {
  const last = freqs.length - 1;
  const type = (i: number): EqFilterType =>
    shelves && i === 0 ? "low-shelf" : shelves && i === last ? "high-shelf" : "peaking";
  return {
    layout: value,
    name,
    bands: freqs.map((freq_hz, i) => ({ type: type(i), freq_hz, q: 0.5 + i / 10 })),
  };
}

const SHELF4 = layout("4", 4, [80, 290, 2656, 10000], true);
const SHELF8 = layout("8", 8, [80, 160, 320, 640, 1280, 2560, 5120, 10000], true);
const TEN = layout("10", 10, [31.5, 63, 125, 250, 500, 1000, 2000, 4000, 8000, 16000]);
const THIRTY_ONE = layout(
  "31",
  31,
  Array.from({ length: 31 }, (_, i) => (i === 30 ? 20000 : 20 * 2 ** (i / 3))),
);
const WINAMP = layout(
  "10_winamp",
  "10_winamp",
  [70, 180, 320, 600, 1000, 3000, 6000, 12000, 14000, 16000],
);
const SPOTIFY = layout("6_spotify", "6_spotify", [60, 150, 400, 1000, 2400, 15000]);
const UNKNOWN = layout("12", 10, [100, 1000]);
const LAYOUTS = [SHELF4, SHELF8, TEN, THIRTY_ONE, WINAMP, SPOTIFY];

const presets = (...names: string[]): Values => ({
  "eq.presets": Object.fromEntries(names.map((n) => [n, { filters: [] }])),
});

describe("suggestedName", () => {
  test("parametric: preset, then the next free suffix", () => {
    expect(suggestedName(null, [])).toBe("preset");
    expect(suggestedName(null, ["preset"])).toBe("preset-2");
    expect(suggestedName(null, ["preset", "preset-2"])).toBe("preset-3");
  });
  test("graphical: graphic-<layout name>, then the next free suffix", () => {
    expect(suggestedName(TEN, [])).toBe("graphic-10");
    expect(suggestedName(WINAMP, [])).toBe("graphic-10_winamp");
    expect(suggestedName(SPOTIFY, [])).toBe("graphic-6_spotify");
    expect(suggestedName(TEN, ["graphic-10"])).toBe("graphic-10-2");
  });
  test("every suggestion passes presetNameProblem", () => {
    const taken = ["preset", "graphic-10", "graphic-10_winamp"];
    for (const l of [null, ...LAYOUTS]) {
      expect(presetNameProblem(suggestedName(l, taken), taken)).toBeNull();
    }
  });
});

describe("layoutDescription", () => {
  test("numbered shelf layouts name their peaking count", () => {
    expect(layoutDescription("4")).toBe("Low shelf, 2 peaking bands, high shelf");
    expect(layoutDescription("5")).toBe("Low shelf, 3 peaking bands, high shelf");
    expect(layoutDescription("8")).toBe("Low shelf, 6 peaking bands, high shelf");
  });
  test("ISO and vendor layouts", () => {
    expect(layoutDescription("10")).toBe("ISO octave bands");
    expect(layoutDescription("15")).toBe("ISO two-thirds-octave bands");
    expect(layoutDescription("31")).toBe("ISO third-octave bands");
    expect(layoutDescription("10_winamp")).toBe("Winamp's band frequencies");
    expect(layoutDescription("6_spotify")).toBe("Spotify's band frequencies, with AutoEQ's Q");
  });
  test("an unknown name has none", () => {
    expect(layoutDescription("12")).toBeNull();
    expect(layoutDescription("")).toBeNull();
  });
});

describe("layoutSummary", () => {
  test("band count and range with bandLabel", () => {
    expect(layoutSummary(SHELF4)).toBe("4 bands · 80–10k Hz");
    expect(layoutSummary(SHELF8)).toBe("8 bands · 80–10k Hz");
    expect(layoutSummary(TEN)).toBe("10 bands · 31.5–16k Hz");
    expect(layoutSummary(THIRTY_ONE)).toBe("31 bands · 20–20k Hz");
    expect(layoutSummary(WINAMP)).toBe("10 bands · 70–16k Hz");
    expect(layoutSummary(SPOTIFY)).toBe("6 bands · 60–15k Hz");
    expect(layoutSummary(UNKNOWN)).toBe("2 bands · 100–1k Hz");
  });
});

describe("newPresetTable", () => {
  test("parametric without a description: only filters", () => {
    expect(newPresetTable(null, "")).toEqual({ filters: [] });
    expect(newPresetTable(null, "  \n ")).toEqual({ filters: [] });
  });
  test("parametric with a description on one line, trimmed", () => {
    expect(newPresetTable(null, " warm ")).toEqual({ description: "warm", filters: [] });
    expect(newPresetTable(null, "a\nb\r\nc\rd")).toEqual({
      description: "a b c d",
      filters: [],
    });
  });
  test("graphical: every band at 0 dB, graphical as the layout's value", () => {
    expect(newPresetTable(TEN, "")).toEqual(presetTable(newGraphicalPreset(TEN, null)));
    expect(newPresetTable(WINAMP, "x\ny")).toEqual(presetTable(newGraphicalPreset(WINAMP, "x y")));
    expect(newPresetTable(WINAMP, "")).toMatchObject({ graphical: "10_winamp" });
    expect(newPresetTable(SHELF4, "")).toMatchObject({ graphical: 4 });
  });
});

describe("createEdit", () => {
  test("writes eq.presets.<name> with the new table", () => {
    expect(createEdit(presets("a"), "b", TEN, "d")).toEqual({
      edit: { set: { "eq.presets.b": newPresetTable(TEN, "d") }, unset: [] },
    });
    expect(createEdit({}, "preset", null, "")).toEqual({
      edit: { set: { "eq.presets.preset": { filters: [] } }, unset: [] },
    });
  });
  test("a name taken in the base, or invalid, is its problem and no edit", () => {
    expect(createEdit(presets("b"), "b", null, "")).toEqual({ problem: "That name is taken." });
    expect(createEdit({}, "off", null, "")).toEqual({ problem: "“off” is reserved." });
    expect(createEdit({}, "", null, "")).toEqual({ problem: "Enter a name." });
  });
});

describe("NewPresetDialog", () => {
  const queue: EditQueue = { run: () => Promise.resolve(true), rendered: () => {} };
  const render = (layouts: EqLayout[] | null, locked = false, set: Values = presets()) =>
    renderToStaticMarkup(
      <NewPresetDialog
        set={set}
        queue={queue}
        layouts={layouts}
        locked={locked}
        select={() => {}}
        onClose={() => {}}
        onImport={() => {}}
      />,
    );
  const inputTag = (html: string, label: string) =>
    html.match(new RegExp(`<input[^>]*aria-label="${label}"[^>]*>`))?.[0] ?? "";
  const button = (html: string, text: string) =>
    html.match(new RegExp(`<button[^>]*>[^<]*${text}`))?.[0] ?? "";

  test("opens parametric with the suggested name and no layout list", () => {
    const html = render(LAYOUTS, false, presets("preset"));
    expect(html).toContain("New preset");
    expect(inputTag(html, "Preset name")).toContain('value="preset-2"');
    expect(inputTag(html, "Parametric")).toContain('checked=""');
    expect(inputTag(html, "Graphical")).not.toContain('checked=""');
    expect(html).not.toContain("ISO octave bands");
    expect(button(html, "Create")).not.toContain('disabled=""');
    expect(button(html, "Import…")).not.toContain('disabled=""');
  });
  test("without layouts Graphical is disabled with a note", () => {
    const html = render(null);
    expect(inputTag(html, "Graphical")).toContain('disabled=""');
    expect(html).toContain("Layouts unavailable");
  });
  test("locked: Create and Import… are disabled", () => {
    const html = render(LAYOUTS, true);
    expect(button(html, "Create")).toContain('disabled=""');
    expect(button(html, "Import…")).toContain('disabled=""');
  });
});
