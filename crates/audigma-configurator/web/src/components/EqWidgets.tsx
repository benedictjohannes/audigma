import { Minus, Plus, X } from "lucide-react";
import { type ReactNode, useEffect, useRef, useState } from "react";
import {
  type ChannelsView,
  type ChannelToggle,
  clampValue,
  FILTER_TYPE_SHORT,
  FILTER_TYPES,
  type NumberField,
  parseNumberText,
  positionColor,
  stepSize,
  stepValue,
  wheelSteps,
} from "../lib/eq";
import { control } from "./Form";

const DANGER = "border-danger";

/** What a stepper hands to its owner: resolves to whether the edit was accepted. */
type Sent = Promise<boolean> | undefined;

/**
 * `− [input] +` for one filter number. Steps (buttons, arrow keys, wheel) go out at once through
 * `onStep`; typed text is sent unchanged through `onCommit` on Enter/blur. The value shown after
 * an edit is kept locally until the prop catches up, so further steps continue from what the
 * user sees; a refused edit drops it.
 */
export function StepperInput(p: {
  field: NumberField;
  /** Accessible name of the input, e.g. "q of filter 2". */
  label: string;
  /** Names the buttons: "Decrease {name}", e.g. "Q of filter 2". */
  name: string;
  value: number | null;
  placeholder?: string;
  invalid?: boolean;
  /** "focus": the wheel steps only while the input is focused; "hover": while the pointer is over. */
  wheel: "focus" | "hover";
  onStep: (value: number) => Sent;
  onCommit: (value: number | null) => Sent;
}) {
  const { field, value } = p;
  const [text, setText] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [local, setLocal] = useState<{ value: number | null; base: number | null } | null>(null);
  const inflight = useRef(0);
  const latest = useRef(value);
  latest.current = value;
  const shown = local ? local.value : value;
  // Where the next step starts: updated at once by `send`, since renders can lag behind events.
  const current = useRef(shown);
  if (inflight.current === 0) current.current = shown;

  // The render caught up with the edits sent so far: show the prop again.
  // biome-ignore lint/correctness/useExhaustiveDependencies: only a changed prop can end the local value
  useEffect(() => {
    if (local && inflight.current === 0 && value !== local.base) setLocal(null);
  }, [value]);

  const send = (to: number | null, sent: Sent) => {
    current.current = to;
    setLocal({ value: to, base: latest.current });
    inflight.current += 1;
    void Promise.resolve(sent).then((ok) => {
      inflight.current -= 1;
      if (inflight.current > 0) return;
      setLocal((cur) => (cur && (ok === false || latest.current !== cur.base) ? null : cur));
    });
  };
  const step = (
    from: number | null,
    direction: 1 | -1,
    mods: { altKey: boolean; shiftKey: boolean },
  ) => {
    const next = stepValue(field, from, direction, stepSize(mods));
    if (next === from) return;
    send(next, p.onStep(next));
  };
  const commit = (): number | null | undefined => {
    if (text === null) return undefined;
    const r = parseNumberText(text);
    if ("error" in r) {
      setError(r.error);
      return undefined;
    }
    setError(null);
    setText(null);
    if (r.value !== current.current) send(r.value, p.onCommit(r.value));
    return r.value;
  };
  const arrow = (direction: 1 | -1, mods: { altKey: boolean; shiftKey: boolean }) => {
    if (text === null) return step(current.current, direction, mods);
    const typed = commit();
    if (typed !== undefined) step(typed, direction, mods);
  };

  const box = useRef<HTMLDivElement>(null);
  const input = useRef<HTMLInputElement>(null);
  const accum = useRef(0);
  const wheelHandler = useRef((_e: WheelEvent) => {});
  wheelHandler.current = (e) => {
    if (p.wheel === "focus" && document.activeElement !== input.current) return;
    const r = wheelSteps(accum.current, e);
    accum.current = r.accum;
    e.preventDefault();
    const direction = r.steps > 0 ? 1 : -1;
    let from =
      text === null
        ? current.current
        : (() => {
            const t = parseNumberText(text);
            return "value" in t ? t.value : current.current;
          })();
    for (let n = 0; n < Math.abs(r.steps); n += 1) {
      const next = stepValue(field, from, direction, stepSize(e));
      if (next === from) break;
      from = next;
    }
    if (r.steps === 0 || from === null || from === current.current) return;
    setText(null);
    setError(null);
    send(from, p.onStep(from));
  };
  useEffect(() => {
    const el = box.current;
    if (!el) return;
    const on = (e: WheelEvent) => wheelHandler.current(e);
    el.addEventListener("wheel", on, { passive: false });
    return () => el.removeEventListener("wheel", on);
  }, []);

  const max = clampValue(field, Number.POSITIVE_INFINITY);
  const min = clampValue(field, Number.NEGATIVE_INFINITY);
  const button = (direction: 1 | -1) => (
    <button
      type="button"
      tabIndex={-1}
      aria-label={`${direction === 1 ? "Increase" : "Decrease"} ${p.name}`}
      disabled={shown !== null && (direction === 1 ? shown >= max : shown <= min)}
      onMouseDown={(e) => e.preventDefault()}
      onClick={(e) => {
        input.current?.focus();
        arrow(direction, e);
      }}
      className={`${control} h-8 px-1`}
    >
      {direction === 1 ? <Plus size={12} aria-hidden /> : <Minus size={12} aria-hidden />}
    </button>
  );
  return (
    <div className="flex flex-col">
      <div ref={box} className="flex items-center gap-0.5">
        {button(-1)}
        <input
          ref={input}
          aria-label={p.label}
          inputMode="decimal"
          placeholder={p.placeholder}
          className={`${control} w-20 font-mono ${p.invalid || error ? DANGER : ""}`}
          value={text ?? (shown === null ? "" : String(shown))}
          onChange={(e) => setText(e.target.value)}
          onBlur={() => commit()}
          onKeyDown={(e) => {
            if (e.key === "Enter") commit();
            else if (e.key === "Escape") {
              // Cancelling typed text is this Escape's whole job; a popover around it stays open.
              if (text !== null) e.stopPropagation();
              setText(null);
              setError(null);
            } else if (e.key === "ArrowUp" || e.key === "ArrowDown") {
              e.preventDefault();
              arrow(e.key === "ArrowUp" ? 1 : -1, e);
            }
          }}
        />
        {button(1)}
      </div>
      {error && <span className="text-xs text-danger">{error}</span>}
    </div>
  );
}

export const NEUTRAL = "var(--color-fg)";

/**
 * A pill toggle with a colour dot: pressed it takes the dot's colour as border and a light tint of it
 * as background; unpressed it is a plain control with muted text and the dot alone keeps the colour.
 */
export function ChannelButton(p: {
  label: string;
  /** Any CSS colour; the neutral foreground for "All". */
  color: string;
  pressed: boolean;
  onClick: () => void;
  title?: string;
}) {
  return (
    <button
      type="button"
      aria-pressed={p.pressed}
      title={p.title}
      onClick={p.onClick}
      className={`inline-flex h-7 items-center gap-1.5 rounded-ant border bg-card px-2 ${p.pressed ? "text-fg" : "border-line text-muted"}`}
      style={
        p.pressed
          ? {
              borderColor: p.color,
              background: `color-mix(in srgb, ${p.color} 15%, transparent)`,
            }
          : undefined
      }
    >
      <span
        aria-hidden
        className="inline-block size-2 rounded-full"
        style={{ background: p.color }}
      />
      {p.label}
    </button>
  );
}

/** "All" plus one toggle per channel position and unknown tokens to remove. */
export function ChannelToggles(p: {
  view: ChannelsView;
  positions: readonly string[];
  onAll: () => void;
  onToggle: (t: ChannelToggle) => void;
  onRemoveUnknown: (token: string) => void;
  /** Extra items after the buttons. */
  children?: ReactNode;
}) {
  const { view } = p;
  return (
    <div className="flex flex-wrap items-center gap-1">
      <ChannelButton label="All" color={NEUTRAL} pressed={view.all} onClick={p.onAll} />
      {view.toggles.map((t) => (
        <ChannelButton
          key={t.position}
          label={t.position}
          color={positionColor(p.positions, t.position)}
          pressed={t.checked}
          onClick={() => p.onToggle(t)}
        />
      ))}
      {view.unknown.map((tok) => (
        <button
          key={tok}
          type="button"
          title={`${tok} is not a channel of this setup; remove it`}
          aria-label={`Remove unknown channel ${tok}`}
          onClick={() => p.onRemoveUnknown(tok)}
          className="inline-flex h-7 items-center gap-1 rounded-sm border border-danger bg-danger-bg px-2 text-danger"
        >
          {tok} <X size={12} aria-hidden />
        </button>
      ))}
      {p.children}
    </div>
  );
}

/** One short button per filter type (`P | LS | …`); the full name is the title and accessible name. */
export function TypeButtons(p: {
  type: string | undefined;
  /** Names the group, e.g. "Type of filter 2". */
  label: string;
  invalid?: boolean;
  onChange: (type: (typeof FILTER_TYPES)[number]) => void;
}) {
  return (
    <fieldset aria-label={p.label} className="m-0 flex min-w-0 flex-wrap gap-0.5 border-0 p-0">
      {FILTER_TYPES.map((t) => (
        <button
          key={t}
          type="button"
          title={t}
          aria-label={t}
          aria-pressed={p.type === t}
          onClick={() => p.onChange(t)}
          className={`${control} h-7 px-1.5 text-xs ${p.type === t ? "border-primary bg-primary-bg text-primary" : p.invalid ? DANGER : ""}`}
        >
          {FILTER_TYPE_SHORT[t]}
        </button>
      ))}
    </fieldset>
  );
}
