import { X } from "lucide-react";
import { forwardRef, type ReactNode, useLayoutEffect, useRef, useState } from "react";
import {
  channelsView,
  type FILTER_TYPES,
  type FilterValue,
  hasGain,
  type NumberField,
  type PresetValue,
  popoverPlacement,
  popoverWidth,
  removeChannelToken,
  setFilterChannels,
} from "../lib/eq";
import { ChannelToggles, StepperInput, TypeButtons } from "./EqWidgets";
import { control } from "./Form";
import { Btn } from "./Navbar";

const WIDTH = 260;
const GAP = 14;

export interface BandPopoverProps {
  /** Filter index. */
  band: number;
  /** The band as the plot draws it: the draft with values written but not yet rendered. */
  filter: FilterValue;
  /** The draft preset, for the channel toggles. */
  preset: PresetValue;
  positions: readonly string[];
  /** Centre of the band's drawn handle, in plot-area px. */
  anchor: { x: number; y: number };
  /** Size of the plot area. */
  box: { w: number; h: number };
  /** The field has an issue. */
  invalid: (field: string) => boolean;
  onType: (type: (typeof FILTER_TYPES)[number]) => void;
  /** A step of a number (buttons, arrows, wheel): coalesced per band, so the handle moves at once. */
  onStep: (field: NumberField, value: number) => Promise<boolean>;
  /** A typed number; `null` removes the key. */
  onCommit: (field: NumberField, value: number | null) => Promise<boolean>;
  /** Writes a change of the preset (channels). */
  onChange: (f: (x: PresetValue) => PresetValue) => void;
  onRemove: () => void;
  onClose: () => void;
}

/** The editing card of one band, placed beside its handle inside the plot overlay. */
export const BandPopover = forwardRef<HTMLDivElement, BandPopoverProps>(
  function BandPopover(p, outer) {
    const { band, filter: f } = p;
    const root = useRef<HTMLDivElement | null>(null);
    const width = popoverWidth(WIDTH, p.box.w);
    const [size, setSize] = useState({ w: width, h: 0 });
    // The height changes with the gain row and wrapped toggles, so it is measured on every render.
    useLayoutEffect(() => {
      const el = root.current;
      if (!el) return;
      const w = el.offsetWidth;
      const h = el.offsetHeight;
      setSize((cur) => (cur.w === w && cur.h === h ? cur : { w, h }));
    });
    const at = popoverPlacement(p.anchor, size, p.box, GAP);
    const n = band + 1;
    const num = (field: NumberField, noun: string, placeholder?: string) => {
      const v = f[field];
      return (
        <StepperInput
          field={field}
          label={`${field} of filter ${n}`}
          name={`${noun} of filter ${n}`}
          value={typeof v === "number" ? v : null}
          placeholder={placeholder}
          invalid={p.invalid(field)}
          wheel="hover"
          onStep={(to) => p.onStep(field, to)}
          onCommit={(to) => p.onCommit(field, to)}
        />
      );
    };
    const row = (label: string, child: ReactNode) => (
      <div className="flex items-start justify-between gap-2">
        <span className="pt-1.5 text-xs text-muted">{label}</span>
        {child}
      </div>
    );
    const view = channelsView(p.preset, band, p.positions);
    return (
      <div
        ref={(el) => {
          root.current = el;
          if (typeof outer === "function") outer(el);
          else if (outer) outer.current = el;
        }}
        role="dialog"
        aria-label={`Band ${n}`}
        className="pointer-events-auto absolute z-10 space-y-2 rounded-ant border border-line bg-card p-2 text-sm shadow-lg"
        style={{ left: at.left, top: at.top, width }}
      >
        <div className="flex items-center justify-between">
          <span className="font-medium">Band {n}</span>
          <button
            type="button"
            aria-label="Close"
            title="Close"
            onClick={p.onClose}
            className={`${control} h-6 px-1`}
          >
            <X size={14} aria-hidden />
          </button>
        </div>
        <TypeButtons
          type={typeof f.type === "string" ? f.type : undefined}
          label={`Type of filter ${n}`}
          invalid={p.invalid("type")}
          onChange={p.onType}
        />
        {row("Freq Hz", num("freq_hz", "Frequency"))}
        {hasGain(f.type) && row("Gain dB", num("gain_db", "Gain"))}
        {row("Q", num("q", "Q", "0.707"))}
        <ChannelToggles
          view={view}
          positions={p.positions}
          onAll={() => p.onChange((x) => setFilterChannels(x, band, null))}
          onToggle={(t) => p.onChange(() => t.next)}
          onRemoveUnknown={(tok) => p.onChange((x) => removeChannelToken(x, band, tok))}
        />
        <Btn danger onClick={p.onRemove}>
          Remove
        </Btn>
      </div>
    );
  },
);
