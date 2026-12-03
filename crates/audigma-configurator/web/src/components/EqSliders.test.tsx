import { describe, expect, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";
import type { EqLayout, EqPresetResponse } from "../generated/types";
import type { PresetValue } from "../lib/eq";
import {
  applySteps,
  bandName,
  bankGap,
  GraphicalView,
  type GraphicalViewProps,
  gainText,
  type QueuedStep,
} from "./EqSliders";

const MINUS = "\u2212";

const shelves: EqLayout = {
  layout: 4,
  name: "4",
  bands: [
    { type: "low-shelf", freq_hz: 80, q: 0.7 },
    { type: "peaking", freq_hz: 1530, q: 1.41 },
    { type: "high-shelf", freq_hz: 8000, q: 0.7 },
  ],
};

const iso10: EqLayout = {
  layout: 10,
  name: "10",
  bands: [31.5, 63, 125, 250, 500, 1000, 2000, 4000, 8000, 16000].map((freq_hz) => ({
    type: "peaking" as const,
    freq_hz,
    q: 1.9013475435644542,
  })),
};

const shelfPreset: PresetValue = {
  description: null,
  graphical: 4,
  filters: [
    { type: "low-shelf", freq_hz: 80, gain_db: 3, q: 0.7 },
    { type: "peaking", freq_hz: 1530, gain_db: -20 },
  ],
};

const full: EqPresetResponse = {
  freqs_hz: [100, 1000],
  preamp_rate_hz: 48000,
  response: {
    channels: [{ position: "FL", magnitude_db: [0, 1] }],
    preamp_db: -3.46,
    skipped: [],
    uniform: true,
  },
};

const render = (over: Partial<GraphicalViewProps>) =>
  renderToStaticMarkup(
    <GraphicalView
      name="g"
      preset={shelfPreset}
      layout={shelves}
      full={full}
      errors={[]}
      locked={false}
      write={async () => true}
      {...over}
    />,
  );

const count = (html: string, s: string) => html.split(s).length - 1;
const tag = (html: string, attr: string) =>
  html.match(new RegExp(`<[a-z]+[^>]*${attr}[^>]*>`))?.[0] ?? "";

describe("gainText", () => {
  test("signed, real minus, 1 decimal, 2 when the hundredth is set", () => {
    expect(gainText(3)).toBe("+3.0");
    expect(gainText(-20)).toBe(`${MINUS}20.0`);
    expect(gainText(0)).toBe("0.0");
    expect(gainText(-0)).toBe("0.0");
    expect(gainText(-0.05)).toBe(`${MINUS}0.05`);
    expect(gainText(1.25)).toBe("+1.25");
    expect(gainText(1.2)).toBe("+1.2");
  });
});

describe("applySteps", () => {
  const steps = (n: number, direction: 1 | -1, size: QueuedStep["size"] = "normal") =>
    Array.from({ length: n }, (): QueuedStep => ({ direction, size }));
  test("every queued step lands once", () => {
    expect(applySteps(0, steps(6, 1))).toBe(0.6);
    expect(applySteps(0.6, steps(6, 1))).toBe(1.2);
    expect(applySteps(1, steps(2, -1, "coarse"))).toBe(-1);
  });
  test("stops at the window and returns null when nothing moves", () => {
    expect(applySteps(11.9, steps(5, 1))).toBe(12);
    expect(applySteps(12, steps(3, 1))).toBeNull();
    expect(applySteps(0, [])).toBeNull();
  });
  test("a step that cannot move is skipped, later ones still apply", () => {
    expect(applySteps(12, [...steps(2, 1), ...steps(1, -1)])).toBe(11.9);
  });
  test("from outside the window only steps toward it move", () => {
    expect(applySteps(-20, steps(2, -1))).toBeNull();
    expect(applySteps(-20, steps(2, 1))).toBe(-19.8);
  });
});

describe("bankGap", () => {
  test("narrows with the band count", () => {
    expect([4, 8].map(bankGap)).toEqual([24, 24]);
    expect([9, 10].map(bankGap)).toEqual([16, 16]);
    expect([11, 15].map(bankGap)).toEqual([4, 4]);
    expect([16, 31].map(bankGap)).toEqual([0, 0]);
  });
});

describe("bandName", () => {
  test("Hz, kHz and the shelf kind", () => {
    expect(bandName("peaking", 63)).toBe("63 Hz");
    expect(bandName("peaking", 1530)).toBe("1.53 kHz");
    expect(bandName("peaking", 31.5)).toBe("31.5 Hz");
    expect(bandName("low-shelf", 80)).toBe("low shelf 80 Hz");
    expect(bandName("high-shelf", 8000)).toBe("high shelf 8 kHz");
  });
});

describe("GraphicalView", () => {
  test("one labeled slider per band, in layout order", () => {
    const html = render({});
    expect(count(html, 'role="slider"')).toBe(3);
    const a = html.indexOf('aria-label="low shelf 80 Hz band"');
    const b = html.indexOf('aria-label="1.53 kHz band"');
    const c = html.indexOf('aria-label="high shelf 8 kHz band"');
    expect(a).toBeGreaterThan(-1);
    expect(b).toBeGreaterThan(a);
    expect(c).toBeGreaterThan(b);
    expect(html).toContain('aria-label="Bands of g"');

    const ten = render({
      preset: { description: null, graphical: 10, filters: [] },
      layout: iso10,
    });
    expect(count(ten, 'role="slider"')).toBe(10);
    expect(ten).toContain('aria-label="31.5 Hz band"');
    expect(ten).toContain('aria-label="16 kHz band"');
  });

  test("a band beyond the window pins the slider and shows the real value", () => {
    const slider = tag(render({}), 'aria-label="1.53 kHz band"');
    expect(slider).toContain('aria-valuenow="-12"');
    expect(slider).toContain(`aria-valuetext="${MINUS}20.0 dB"`);
    expect(slider).toContain('aria-valuemin="-12"');
    expect(slider).toContain('aria-valuemax="12"');
    expect(slider).toContain('aria-orientation="vertical"');
    const html = render({});
    expect(html).toContain(`title="${MINUS}20.0 dB: beyond the ±12 dB slider range"`);
  });

  test("readouts, shelf tags and labels", () => {
    const html = render({});
    expect(html).toContain(">+3.0<");
    expect(html).toContain(`>${MINUS}20.0<`);
    expect(html).toContain(">0.0<");
    expect(html).toContain(">LS<");
    expect(html).toContain(">HS<");
    expect(html).toContain(">1.53k<");
    const fine = render({
      preset: {
        description: null,
        graphical: 4,
        filters: [{ type: "peaking", freq_hz: 1530, gain_db: -0.05 }],
      },
    });
    expect(fine).toContain(`>${MINUS}0.05<`);
  });

  test("reset is disabled at 0 dB only", () => {
    const html = render({});
    expect(tag(html, 'aria-label="Reset high shelf 8 kHz to 0 dB"')).toContain('disabled=""');
    expect(tag(html, 'aria-label="Reset low shelf 80 Hz to 0 dB"')).not.toContain('disabled=""');
  });

  test("toolbar: preamp, the curve switch off by default, convert", () => {
    const html = render({});
    expect(html).toContain(`auto-preamp ${MINUS}3.5 dB at 48 kHz`);
    expect(html).toContain('role="switch"');
    expect(html).toContain('aria-checked="false"');
    expect(html).toContain("Show curve");
    expect(html).toContain("Convert to parametric");
    expect(html).not.toContain('role="img"');
  });

  test("errors show above the bank", () => {
    const html = render({ errors: ["gain_db: too low"] });
    expect(html).toContain("gain_db: too low");
    expect(html.indexOf("gain_db: too low")).toBeLessThan(html.indexOf('role="slider"'));
  });

  test("locked disables the sliders and convert", () => {
    const html = render({ locked: true });
    expect(count(html, 'aria-disabled="true"')).toBe(3);
    expect(html).toMatch(/<button[^>]*disabled=""[^>]*>(<[^>]*>)*Convert to parametric/);
  });

  test("a broken preset shows no slider, the explanation, the errors and convert", () => {
    const html = render({
      preset: {
        description: null,
        graphical: 4,
        filters: [{ type: "peaking", freq_hz: 1000, gain_db: 2 }],
      },
      errors: ["something is off"],
    });
    expect(html).not.toContain('role="slider"');
    expect(html).toContain("do not match its graphical layout");
    expect(html).toContain("something is off");
    expect(html).toContain("Convert to parametric");
    expect(html).not.toContain("Show curve");
  });

  test("an unknown layout shows no slider and says so", () => {
    const html = render({
      preset: { description: null, graphical: "99", filters: [] },
      layout: null,
    });
    expect(html).not.toContain('role="slider"');
    expect(html).toContain("unknown");
    expect(html).toContain("Convert to parametric");
    expect(html).not.toContain("Show curve");
  });

  test("layouts not loaded yet: no slider, no convert, not called unknown", () => {
    const html = render({ layout: null, layoutsLoaded: false });
    expect(html).not.toContain('role="slider"');
    expect(html).toContain("Loading layouts");
    expect(html).not.toContain("unknown");
    expect(html).not.toContain("Convert to parametric");
    expect(html).not.toContain("Show curve");
  });
});
