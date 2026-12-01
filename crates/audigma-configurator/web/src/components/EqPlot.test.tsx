import { describe, expect, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";
import { BandHandles } from "./EqHandles";
import { ChannelViewToggle, EqPlot, MARGIN, plotScales } from "./EqPlot";

const curve = (magnitudeDb: number[]) => ({
  key: "preset:all",
  part: "preset" as const,
  position: null,
  color: "#123456",
  style: "dashed" as const,
  magnitudeDb,
});

describe("plotScales", () => {
  test("bound to the plot area and invertible", () => {
    const s = plotScales(500, 200, -12, 12);
    expect(s.x(10)).toBe(0);
    expect(s.x(20000)).toBeCloseTo(500, 6);
    expect(s.y(12)).toBe(0);
    expect(s.y(-12)).toBe(200);
    expect(s.freq(s.x(1000))).toBeCloseTo(1000, 6);
    expect(s.db(s.y(3))).toBeCloseTo(3, 9);
  });
});

describe("EqPlot", () => {
  const base = { freqs: [100, 1000], height: 100, ariaLabel: "test plot" };
  test("renders a labeled image with a styled, clipped curve", () => {
    const html = renderToStaticMarkup(<EqPlot {...base} curves={[curve([0, 6])]} />);
    expect(html).toContain('role="img"');
    expect(html).toContain('aria-label="test plot"');
    expect(html).toContain('stroke-dasharray="6 4"');
    expect(html).toContain('stroke="#123456"');
    expect(html).toContain("clip-path=");
  });
  test("greyed drops the curve color", () => {
    const html = renderToStaticMarkup(<EqPlot {...base} curves={[curve([0, 6])]} greyed />);
    expect(html).not.toContain('stroke="#123456"');
  });
  test("range frozen by the caller sets the horizontal grid", () => {
    const html = renderToStaticMarkup(<EqPlot {...base} curves={[]} range={[-6, 6]} />);
    expect(html).toContain(">-6<");
    expect(html).not.toContain(">-12<");
  });
  test("message is drawn", () => {
    const html = renderToStaticMarkup(
      <EqPlot {...base} curves={[]} message="No preset selected" />,
    );
    expect(html).toContain("No preset selected");
  });
  test("overlays get the scales", () => {
    const html = renderToStaticMarkup(
      <EqPlot
        {...base}
        curves={[]}
        range={[-12, 12]}
        svgOverlay={(s) => <circle data-test="svg" cx={s.x(1000)} cy={s.y(0)} r={3} />}
        htmlOverlay={(s) => <span data-test="html">{`${s.lo}/${s.hi}/${s.height}`}</span>}
      />,
    );
    expect(html).toContain('data-test="svg"');
    expect(html).toContain('cy="50"');
    expect(html).toContain("-12/12/100");
    expect(html).toContain(`left:${MARGIN.left}px`);
  });
});

describe("ChannelViewToggle", () => {
  test("hidden below two positions", () => {
    const html = renderToStaticMarkup(
      <ChannelViewToggle positions={["FL"]} view="all" onChange={() => {}} />,
    );
    expect(html).toBe("");
  });
  test("All plus one button per position", () => {
    const html = renderToStaticMarkup(
      <ChannelViewToggle positions={["FL", "FR"]} view="FR" onChange={() => {}} />,
    );
    expect(html).toContain(">All<");
    expect(html).toContain(">FL<");
    expect(html).toContain(">FR<");
  });
});

describe("BandHandles", () => {
  const handle = (index: number, over: object = {}) => ({
    index,
    freq: 1000,
    db: 3,
    color: "#abcdef" as string | null,
    hollow: false,
    gain: true,
    ...over,
  });
  const render = (selected: number | null) =>
    renderToStaticMarkup(
      <svg role="img" aria-label="plot">
        <BandHandles
          handles={[handle(0), handle(1, { color: null, hollow: true })]}
          filters={[
            { type: "peaking", freq_hz: 1000, gain_db: 3, q: 1 },
            { type: "notch", freq_hz: 50 },
          ]}
          scales={plotScales(500, 100, -12, 12)}
          selected={selected}
          override={null}
          dragging={null}
          disabled={false}
          addRefusal={null}
          onSelect={() => {}}
          onOpen={() => {}}
          onClear={() => {}}
          onAdd={() => {}}
          onStepQ={() => {}}
          onDragStart={() => {}}
          onDrag={() => {}}
          onDragEnd={() => {}}
        />
      </svg>,
    );
  test("one labeled button per handle", () => {
    const html = render(null);
    expect(html.match(/role="button"/g)?.length).toBe(2);
    expect(html).toContain('aria-label="Band 1: peaking, 1000 Hz, +3 dB, Q 1"');
    expect(html).toContain('aria-label="Band 2: notch, 50 Hz"');
    expect(html).not.toContain("stroke-primary");
  });
  test("handles carry their band index", () => {
    const html = render(null);
    expect(html).toContain('data-band="0"');
    expect(html).toContain('data-band="1"');
  });
  test("the background rect comes before the handles", () => {
    const html = render(null);
    expect(html.indexOf("<rect")).toBeGreaterThan(-1);
    expect(html.indexOf("<rect")).toBeLessThan(html.indexOf("data-band"));
  });
  test("a refusal becomes the rect's title", () => {
    const html = renderToStaticMarkup(
      <svg role="img" aria-label="plot">
        <BandHandles
          handles={[]}
          filters={[]}
          scales={plotScales(500, 100, -12, 12)}
          selected={null}
          override={null}
          dragging={null}
          disabled={false}
          addRefusal="at most 32 filters per preset"
          onSelect={() => {}}
          onOpen={() => {}}
          onClear={() => {}}
          onAdd={() => {}}
          onStepQ={() => {}}
          onDragStart={() => {}}
          onDrag={() => {}}
          onDragEnd={() => {}}
        />
      </svg>,
    );
    expect(html).toContain("<title>at most 32 filters per preset</title>");
  });
  test("selected one gets the ring", () => {
    expect(render(1).match(/stroke-primary/g)?.length).toBe(1);
  });
  test("hollow handle has the card fill, filled one the color", () => {
    const html = render(null);
    expect(html.match(/fill-card/g)?.length).toBeGreaterThanOrEqual(1);
    expect(html).toContain('fill="#abcdef"');
  });
});
