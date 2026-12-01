import { describe, expect, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";
import type { FilterValue, PresetValue } from "../lib/eq";
import { BandPopover, type BandPopoverProps } from "./EqPopover";

const none = () => Promise.resolve(true);

function popover(filter: FilterValue, band = 1) {
  const preset: PresetValue = { description: null, filters: [{}, filter] };
  const props: BandPopoverProps = {
    band,
    filter,
    preset,
    positions: ["FL", "FR"],
    anchor: { x: 100, y: 50 },
    box: { w: 500, h: 200 },
    invalid: () => false,
    onType: () => {},
    onStep: none,
    onCommit: none,
    onChange: () => {},
    onRemove: () => {},
    onClose: () => {},
  };
  return renderToStaticMarkup(<BandPopover {...props} />);
}

describe("BandPopover", () => {
  test("a peaking band shows type, freq, gain, Q, channels and Remove", () => {
    const html = popover({ type: "peaking", freq_hz: 1000, gain_db: 3, q: 0.9 });
    expect(html).toContain("Band 2");
    expect(html).toMatch(
      /aria-label="peaking"[^>]*aria-pressed="true"|aria-pressed="true"[^>]*aria-label="peaking"/,
    );
    expect(html).toContain('aria-label="notch"');
    expect(html).toContain('aria-label="freq_hz of filter 2"');
    expect(html).toContain('value="1000"');
    expect(html).toContain('aria-label="gain_db of filter 2"');
    expect(html).toContain('value="3"');
    expect(html).toContain('aria-label="q of filter 2"');
    expect(html).toContain('value="0.9"');
    expect(html).toContain('placeholder="0.707"');
    expect(html).toContain(">FL<");
    expect(html).toContain(">All<");
    expect(html).toContain("Remove");
    expect(html).toContain('aria-label="Close"');
  });
  test("a notch has no gain field", () => {
    const html = popover({ type: "notch", freq_hz: 500, q: 2 });
    expect(html).not.toContain("gain_db of filter");
    expect(html).toContain('aria-label="freq_hz of filter 2"');
  });
});
