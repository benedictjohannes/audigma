import { useEffect, useRef, useState } from "react";
import type { ConfigValue, EqLayout } from "../generated/types";
import type { Values } from "../lib/catalog";
import {
  bandLabel,
  type DraftEdit,
  type EditQueue,
  newGraphicalPreset,
  presetNameProblem,
  presetNames,
  presetTable,
  uniqueName,
} from "../lib/eq";
import { control } from "./Form";
import { Btn } from "./Navbar";
import { Alert, Modal } from "./ui";

/** The name offered for a new preset: parametric when `layout` is null, else `graphic-<name>`. */
export function suggestedName(layout: EqLayout | null, taken: readonly string[]): string {
  return uniqueName(layout === null ? "preset" : `graphic-${layout.name}`, taken);
}

const LAYOUT_DESCRIPTIONS: Record<string, string> = {
  "10": "ISO octave bands",
  "15": "ISO two-thirds-octave bands",
  "31": "ISO third-octave bands",
  "10_winamp": "Winamp's band frequencies",
  "6_spotify": "Spotify's band frequencies, with AutoEQ's Q",
};

/** UI text for a layout row, keyed by layout name; null for an unknown name. */
export function layoutDescription(name: string): string | null {
  if (/^[4-8]$/.test(name)) {
    return `Low shelf, ${Number(name) - 2} peaking bands, high shelf`;
  }
  return LAYOUT_DESCRIPTIONS[name] ?? null;
}

/** "N bands · <first>–<last> Hz" with bandLabel. */
export function layoutSummary(layout: EqLayout): string {
  const { bands } = layout;
  const first = bands[0]?.freq_hz ?? 0;
  const last = bands[bands.length - 1]?.freq_hz ?? 0;
  return `${bands.length} bands · ${bandLabel(first)}–${bandLabel(last)} Hz`;
}

/**
 * The table written for a new preset: parametric (no filters) when `layout` is null, else every
 * band of `layout` at 0 dB. The description goes on one line; blank means none.
 */
export function newPresetTable(layout: EqLayout | null, description: string): ConfigValue {
  const text = description.replace(/\r\n|\r|\n/g, " ").trim();
  const d = text === "" ? null : text;
  return presetTable(
    layout === null ? { description: d, filters: [] } : newGraphicalPreset(layout, d),
  );
}

/** The edit that creates preset `name` over `base`, or the name's problem against `base`. */
export function createEdit(
  base: Values,
  name: string,
  layout: EqLayout | null,
  description: string,
): { edit: DraftEdit } | { problem: string } {
  const problem = presetNameProblem(name, presetNames(base));
  if (problem !== null) return { problem };
  return {
    edit: { set: { [`eq.presets.${name}`]: newPresetTable(layout, description) }, unset: [] },
  };
}

type Kind = "parametric" | "graphical";

const segment =
  "flex h-8 cursor-pointer items-center px-3 has-checked:bg-primary has-checked:text-white has-disabled:cursor-not-allowed has-disabled:opacity-50 has-focus-visible:outline-2 has-focus-visible:outline-primary";

export function NewPresetDialog(p: {
  set: Values;
  queue: EditQueue;
  layouts: EqLayout[] | null;
  locked: boolean;
  select: (name: string) => void;
  onClose: () => void;
  onImport: () => void;
}) {
  const [kind, setKind] = useState<Kind>("parametric");
  const [layoutName, setLayoutName] = useState<string | null>(null);
  const [typed, setTyped] = useState<string | null>(null);
  const [description, setDescription] = useState("");
  const [busy, setBusy] = useState(false);
  /** The problem the queue found for `name` when Create ran (e.g. taken meanwhile). */
  const [late, setLate] = useState<{ name: string; problem: string } | null>(null);
  const [refused, setRefused] = useState(false);
  const nameInput = useRef<HTMLInputElement>(null);
  useEffect(() => nameInput.current?.focus(), []);

  const layouts = p.layouts ?? [];
  const layout =
    p.layouts === null || kind === "parametric"
      ? null
      : (layouts.find((l) => l.name === (layoutName ?? "10")) ?? layouts[0] ?? null);
  const graphical = kind === "graphical" && layout !== null;
  const name = typed ?? suggestedName(layout, presetNames(p.set));
  const problem = late?.name === name ? late.problem : presetNameProblem(name, presetNames(p.set));
  const canCreate = problem === null && !busy && !p.locked && (kind === "parametric" || graphical);

  const create = async () => {
    if (!canCreate) return;
    setBusy(true);
    setRefused(false);
    const found: { problem: string | null } = { problem: null };
    const ok = await p.queue.run((base) => {
      const r = createEdit(base, name, layout, description);
      if ("problem" in r) {
        found.problem = r.problem;
        return null;
      }
      return r.edit;
    });
    if (ok) {
      p.select(name);
      p.onClose();
      return;
    }
    setBusy(false);
    if (found.problem !== null) setLate({ name, problem: found.problem });
    else setRefused(true);
  };

  const onKeyDown = (e: React.KeyboardEvent) => {
    if (e.key !== "Enter" || e.nativeEvent.isComposing) return;
    e.preventDefault();
    void create();
  };

  return (
    <Modal title="New preset" onClose={p.onClose}>
      <div className="space-y-3">
        <label className="block space-y-1">
          <span className="font-semibold">Name</span>
          <input
            ref={nameInput}
            aria-label="Preset name"
            className={`${control} w-full font-mono`}
            value={name}
            disabled={busy}
            onChange={(e) => setTyped(e.target.value)}
            onKeyDown={onKeyDown}
          />
        </label>
        {problem !== null && <p className="text-danger">{problem}</p>}
        <label className="block space-y-1">
          <span className="font-semibold">Description</span>
          <input
            aria-label="Description"
            className={`${control} w-full`}
            value={description}
            placeholder="Optional"
            disabled={busy}
            onChange={(e) => setDescription(e.target.value)}
            onKeyDown={onKeyDown}
          />
        </label>
        <fieldset className="space-y-1">
          <legend className="mb-1 font-semibold">Kind</legend>
          <div className="flex flex-wrap items-center gap-2">
            <div className="inline-flex overflow-hidden rounded-ant border border-line">
              <label className={segment}>
                <input
                  type="radio"
                  name="new-preset-kind"
                  aria-label="Parametric"
                  className="sr-only"
                  checked={kind === "parametric"}
                  disabled={busy}
                  onChange={() => setKind("parametric")}
                />
                Parametric
              </label>
              <label className={`${segment} border-l border-line`}>
                <input
                  type="radio"
                  name="new-preset-kind"
                  aria-label="Graphical"
                  className="sr-only"
                  checked={kind === "graphical"}
                  disabled={busy || p.layouts === null}
                  onChange={() => setKind("graphical")}
                />
                Graphical
              </label>
            </div>
            {p.layouts === null && <span className="text-muted">Layouts unavailable</span>}
          </div>
        </fieldset>
        {kind === "graphical" && p.layouts !== null && (
          <fieldset>
            <legend className="mb-1 font-semibold">Layout</legend>
            <div className="max-h-72 divide-y divide-line-soft overflow-auto rounded-ant border border-line">
              {layouts.map((l) => {
                const text = layoutDescription(l.name);
                return (
                  <label
                    key={l.name}
                    className="flex cursor-pointer items-start gap-2 px-2 py-1.5 hover:bg-primary-bg has-checked:bg-primary-bg"
                  >
                    <input
                      type="radio"
                      name="new-preset-layout"
                      className="mt-1 accent-primary"
                      checked={layout?.name === l.name}
                      disabled={busy}
                      onChange={() => setLayoutName(l.name)}
                    />
                    <span className="min-w-0">
                      <span className="font-mono font-semibold">{l.name}</span>
                      {text !== null && <span> — {text}</span>}
                      <span className="block text-muted">{layoutSummary(l)}</span>
                    </span>
                  </label>
                );
              })}
            </div>
          </fieldset>
        )}
        {refused && <Alert kind="error">The draft refused the preset.</Alert>}
        <div className="flex items-center gap-2">
          <Btn disabled={p.locked || busy} onClick={p.onImport}>
            Import…
          </Btn>
          <span className="ml-auto" />
          <Btn onClick={p.onClose}>Cancel</Btn>
          <Btn primary disabled={!canCreate} onClick={() => void create()}>
            Create
          </Btn>
        </div>
      </div>
    </Modal>
  );
}
