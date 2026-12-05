import { beforeAll, describe, expect, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";
import { ConvolutionPage } from "./Convolution";

const props = { locked: null, refresh: () => undefined, onBack: () => undefined };

// The page reads its preset from the URL hash; a server render has no `location`.
beforeAll(() => {
  Object.assign(globalThis, { location: { hash: "#/convolution" } });
});

describe("ConvolutionPage", () => {
  test("lists the draft's presets and marks the selected one", () => {
    const html = renderToStaticMarkup(
      <ConvolutionPage
        {...props}
        set={{
          "convolution.preset": "room",
          "convolution.presets": { room: { file: "a.wav" }, cans: { file: "b.wav" } },
        }}
      />,
    );
    expect(html).toContain('<option value="cans">cans</option>');
    expect(html).toMatch(/<option value="room"[^>]*>room<\/option>/);
    expect(html).toContain(">selected<");
    expect(html).toContain("Import IR");
    expect(html).toContain("Back to the form");
  });
  test("without presets it points at the import", () => {
    const html = renderToStaticMarkup(<ConvolutionPage {...props} set={{}} />);
    expect(html).toContain("No presets yet");
  });
});
