import { Check, FileUp, Pencil, Plus, X } from "lucide-react";
import { type ReactNode, useEffect, useRef, useState } from "react";
import type { EqLayout, Issue } from "../generated/types";
import type { Values } from "../lib/catalog";
import { api } from "../lib/client";
import {
  addFilter,
  addFilterAt,
  addFilterRefusal,
  bandHandles,
  type ChannelView,
  channelsView,
  type DraftEdit,
  deleteBlocker,
  type EditQueue,
  errorsUnder,
  FILTER_TYPES,
  fallbackView,
  handlePoint,
  hasGain,
  isTypingTarget,
  type LegendEntry,
  layoutOf,
  type NumberField,
  nudge,
  type PresetValue,
  positionsOf,
  preampText,
  presetCurves,
  presetNameProblem,
  presetNames,
  presetTable,
  presetValue,
  removeChannelToken,
  removeFilter,
  renameEdit,
  setAsButtons,
  setDescription,
  setFilterChannels,
  setFilterNumber,
  setFilterType,
  setFilterValues,
  skippedIndexes,
  slotChips,
  under,
  uniqueName,
} from "../lib/eq";
import { BandHandles, drawn, useBandEdits } from "./EqHandles";
import { ImportDialog } from "./EqImport";
import { NewPresetDialog } from "./EqNewPreset";
import { ChannelViewToggle, EqPlot, Legend, useLatest } from "./EqPlot";
import { BandPopover } from "./EqPopover";
import { GraphicalView } from "./EqSliders";
import { ChannelToggles, StepperInput } from "./EqWidgets";
import { control } from "./Form";
import { Btn } from "./Navbar";
import { Alert, Tag } from "./ui";

export interface EditorProps {
  set: Values;
  issues: Issue[];
  fieldErrors: Record<string, string>;
  queue: EditQueue;
  selected: string | null;
  select: (name: string) => void;
  /** The page is locked: plot handles do not react. */
  locked: boolean;
  /** The graphical band layouts; null until loaded. */
  layouts: EqLayout[] | null;
}

const FILTER_ROW = /\.filters\[\d+\]/;
const DANGER = "border-danger";

// ---- chips ----------------------------------------------------------------------------------

function Chip(p: {
  active?: boolean;
  disabled?: boolean;
  title?: string;
  onClick: () => void;
  children: ReactNode;
}) {
  return (
    <button
      type="button"
      aria-pressed={p.active ?? false}
      disabled={p.disabled}
      title={p.title}
      onClick={p.onClick}
      className={`inline-flex h-7 items-center gap-1.5 rounded-full border px-3 text-sm disabled:cursor-not-allowed disabled:opacity-50 ${
        p.active
          ? "border-primary bg-primary-bg text-primary"
          : "border-line bg-card hover:border-primary"
      }`}
    >
      {p.children}
    </button>
  );
}

/** The "Presets" heading with the actions that make a preset: the new preset dialog, import a file. */
export function PresetsHeader(p: EditorProps) {
  const [dialog, setDialog] = useState<"new" | "import" | null>(null);
  return (
    <div className="flex flex-wrap items-center justify-between gap-2 pt-2">
      <h3 className="px-1 text-sm font-semibold">Presets</h3>
      <div className="flex flex-wrap items-center gap-2">
        <Btn disabled={p.locked} onClick={() => setDialog("new")}>
          <Plus size={14} aria-hidden /> Add…
        </Btn>
        <Btn
          disabled={p.locked}
          title="Import an Equalizer APO / AutoEQ file"
          onClick={() => setDialog("import")}
        >
          <FileUp size={14} aria-hidden /> Import…
        </Btn>
      </div>
      {dialog === "new" && (
        <NewPresetDialog
          set={p.set}
          queue={p.queue}
          layouts={p.layouts}
          locked={p.locked}
          select={p.select}
          onClose={() => setDialog(null)}
          onImport={() => setDialog("import")}
        />
      )}
      {dialog === "import" && (
        <ImportDialog
          set={p.set}
          queue={p.queue}
          select={p.select}
          onClose={() => setDialog(null)}
        />
      )}
    </div>
  );
}

/** The slot chips, a divider and one chip per preset. */
export function PresetChips(p: EditorProps) {
  const names = presetNames(p.set);
  const [primary, overlay] = slotChips(p.set, p.selected);
  return (
    <div className="flex flex-wrap items-center gap-2">
      {[primary, overlay].map((c) => {
        const label = c.slot === "primary" ? "Primary" : "Overlay";
        const why = c.preset === null ? "off" : c.missing ? "no such preset" : undefined;
        return (
          <Chip
            key={c.slot}
            active={c.active}
            disabled={c.disabled}
            title={why && `${label} is ${why}`}
            onClick={() => c.preset && p.select(c.preset)}
          >
            {label}: {c.preset ?? "off"}
            {c.duplicate && <span className="text-muted">(ignored: same as primary)</span>}
          </Chip>
        );
      })}
      <span className="mx-1 h-5 w-px bg-line" aria-hidden />
      {names.map((n) => {
        const bad = under(p.issues, `eq.presets.${n}`).length > 0;
        return (
          <Chip key={n} active={n === p.selected} onClick={() => p.select(n)}>
            {n}
            {bad && (
              <span
                role="img"
                aria-label="has problems"
                className="h-1.5 w-1.5 rounded-full bg-danger"
              />
            )}
          </Chip>
        );
      })}
    </div>
  );
}

// ---- editor ---------------------------------------------------------------------------------

/** Sends a change of one preset, built from the value the queue last accepted. */
function writePreset(
  queue: EditQueue,
  name: string,
  f: (p: PresetValue) => PresetValue | null,
  coalesce?: string,
) {
  return queue.run(
    (base) => {
      const table = base["eq.presets"];
      if (typeof table !== "object" || table === null || !(name in table)) return null;
      const next = f(presetValue(base, name));
      if (next === null) return null;
      return { set: { [`eq.presets.${name}`]: presetTable(next) }, unset: [] };
    },
    { coalesce },
  );
}

export function PresetEditor(p: EditorProps & { name: string }) {
  const { name, set, queue } = p;
  const prefix = `eq.presets.${name}`;
  const preset = presetValue(set, name);
  const response = useResponse(name, set);
  const [view, setView] = useState<ChannelView>("all");
  const shown = fallbackView(view, response.positions);
  const curves = response.full ? presetCurves(response.full.response, shown) : [];
  const legend: LegendEntry[] = curves.flatMap((c) =>
    shown === "all" && c.position !== null
      ? [
          {
            key: c.key,
            label: c.position,
            color: c.color,
            style: c.style,
          },
        ]
      : [],
  );
  const top = [
    ...under(p.issues, prefix)
      .filter((i) => !FILTER_ROW.test(i.path ?? ""))
      .map((i) => i.message),
    ...errorsUnder(p.fieldErrors, prefix)
      .filter(([path]) => !FILTER_ROW.test(path))
      .map(([, m]) => m),
  ];
  const [primary, overlay] = setAsButtons(set, name);
  const blocker = deleteBlocker(set, name);
  const refused = addFilterRefusal(preset);
  const [selection, setSelection] = useState<{ band: number; from: "plot" | "table" } | null>(null);
  const band = selection !== null && selection.band < preset.filters.length ? selection.band : null;
  // Open for the selected band; a table selection or no band closes it.
  const [popover, setPopover] = useState(false);
  const open = popover && band !== null && !p.locked;
  const select = (i: number, from: "plot" | "table") => {
    if (from === "table") setPopover(false);
    setSelection((cur) => (cur?.band === i && cur.from === from ? cur : { band: i, from }));
  };
  const popoverBox = useRef<HTMLDivElement | null>(null);
  const closePopover = (refocus: boolean) => {
    setPopover(false);
    const el = popoverBox.current;
    if (!refocus || band === null || !el?.contains(document.activeElement)) return;
    card.current?.querySelector<SVGElement>(`[data-band="${band}"]`)?.focus();
  };
  // biome-ignore lint/correctness/useExhaustiveDependencies: only the end of the selection or the lock closes
  useEffect(() => {
    if (popover && (band === null || p.locked)) setPopover(false);
  }, [band === null, p.locked]);
  const drag = useBandEdits(
    (i, v, key) => writePreset(queue, name, (x) => setFilterValues(x, i, v), key),
    preset.filters,
    name,
  );

  const card = useRef<HTMLDivElement>(null);
  const keyHandler = useRef((_e: KeyboardEvent) => {});
  keyHandler.current = (e) => {
    if (e.key === "Escape" && open && !e.defaultPrevented) {
      closePopover(true);
      return;
    }
    if (band === null || p.locked || drag.active !== null || e.defaultPrevented) return;
    if (e.ctrlKey || e.metaKey) return;
    if (isTypingTarget(e.target instanceof HTMLElement ? e.target : null)) return;
    const inCard = e.target instanceof Node && card.current?.contains(e.target);
    if (e.target !== document.body && !inCard) return;
    if (e.key === "Delete" || e.key === "Backspace") {
      if (e.altKey) return;
      e.preventDefault();
      void writePreset(queue, name, (x) => removeFilter(x, band));
      setSelection(null);
      setPopover(false);
      return;
    }
    const step = nudge(drag.startFilter(band), e.key, e);
    if (step === null) return;
    e.preventDefault();
    void drag.write(band, { [step.field]: step.value });
  };
  useEffect(() => {
    const on = (e: KeyboardEvent) => keyHandler.current(e);
    document.addEventListener("keydown", on);
    return () => document.removeEventListener("keydown", on);
  }, []);

  const outside = useRef((_e: PointerEvent) => {});
  outside.current = (e) => {
    if (!open || !(e.target instanceof Element)) return;
    if (popoverBox.current?.contains(e.target) || e.target.closest("[data-band]")) return;
    setPopover(false);
  };
  useEffect(() => {
    const on = (e: PointerEvent) => outside.current(e);
    document.addEventListener("pointerdown", on);
    return () => document.removeEventListener("pointerdown", on);
  }, []);

  const graphical = preset.graphical !== undefined;
  return (
    <div ref={card} className="min-w-0 space-y-3 rounded-ant border border-line-soft bg-card p-3">
      <div className="flex flex-wrap items-center gap-2">
        <NameInput name={name} set={set} queue={queue} select={p.select} locked={p.locked} />
        <Btn
          onClick={() => {
            let made = "";
            void queue
              .run((base) => {
                const table = base["eq.presets"] as Record<string, never>;
                if (!(name in table)) return null;
                made = uniqueName(`${name}-copy`, presetNames(base));
                return { set: { [`eq.presets.${made}`]: table[name] }, unset: [] };
              })
              .then((ok) => ok && p.select(made));
          }}
        >
          Duplicate
        </Btn>
        <Btn
          danger
          disabled={blocker !== null}
          title={blocker ?? undefined}
          onClick={() => {
            if (preset.filters.length > 0 && !window.confirm(`Delete preset ${name}?`)) return;
            void queue.run(() => ({ set: {}, unset: [prefix] }));
          }}
        >
          Delete
        </Btn>
        {blocker && <span className="text-sm text-muted">{blocker}</span>}
        <fieldset className="m-0 ml-auto flex min-w-0 flex-wrap items-center gap-1 border-0 p-0">
          <legend className="sr-only">Set as</legend>
          <span className="mr-1 text-sm text-muted" aria-hidden>
            Set as
          </span>
          {[primary, overlay].map((b) => (
            <button
              key={b.slot}
              type="button"
              aria-pressed={b.pressed}
              disabled={b.disabled !== null}
              title={b.disabled ?? undefined}
              onClick={() => void queue.run((): DraftEdit => ({ set: b.edit, unset: [] }))}
              className={`${control} px-3 ${b.pressed ? "border-primary bg-primary-bg text-primary" : ""}`}
            >
              {b.slot === "primary" ? "Primary" : "Overlay"}
            </button>
          ))}
        </fieldset>
      </div>
      <InlineEdit
        label="Edit description"
        inputLabel="Description"
        value={preset.description ?? ""}
        placeholder="No description"
        locked={p.locked}
        textClass="text-muted"
        inputClass="w-full"
        wide
        onSave={(t) => writePreset(queue, name, (x) => setDescription(x, t))}
      />
      {top.map((m) => (
        <Alert key={m} kind="error">
          {m}
        </Alert>
      ))}
      {graphical ? (
        <GraphicalView
          name={name}
          preset={preset}
          layout={p.layouts === null ? null : layoutOf(p.layouts, preset.graphical)}
          layoutsLoaded={p.layouts !== null}
          full={response.full}
          errors={[
            ...under(p.issues, prefix)
              .filter((i) => FILTER_ROW.test(i.path ?? ""))
              .map((i) => i.message),
            ...errorsUnder(p.fieldErrors, prefix)
              .filter(([path]) => FILTER_ROW.test(path))
              .map(([, m]) => m),
          ]}
          locked={p.locked}
          write={(f, coalesce) => writePreset(queue, name, f, coalesce)}
        />
      ) : (
        <>
          <div className="space-y-1">
            <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
              <ChannelViewToggle positions={response.positions} view={shown} onChange={setView} />
              {response.full && (
                <span className="text-sm text-muted">
                  {preampText(response.full.response.preamp_db, response.full.preamp_rate_hz)}
                </span>
              )}
              {response.skipped.length > 0 && (
                <span className="text-sm text-muted">
                  {response.skipped.length} filter{response.skipped.length === 1 ? "" : "s"} left
                  out of the curve
                </span>
              )}
            </div>
            <EqPlot
              freqs={response.full?.freqs_hz ?? []}
              curves={curves}
              height={260}
              range={drag.frozen ?? undefined}
              ariaLabel={`Frequency response of preset ${name}`}
              svgOverlay={(s) => (
                <BandHandles
                  handles={bandHandles(
                    preset,
                    shown,
                    response.positions,
                    skippedIndexes(response.skipped, name),
                  )}
                  filters={preset.filters}
                  scales={s}
                  selected={band}
                  override={drag.override}
                  dragging={drag.active}
                  disabled={p.locked}
                  addRefusal={refused}
                  onSelect={(i) => select(i, "plot")}
                  onOpen={() => setPopover(true)}
                  onClear={() => setSelection(null)}
                  onAdd={(freq, db) => {
                    let index = -1;
                    void writePreset(queue, name, (x) => {
                      const r = addFilterAt(x, freq, db, shown);
                      if ("refused" in r) return null;
                      index = r.index;
                      return r.next;
                    }).then((ok) => {
                      if (!ok) return;
                      select(index, "plot");
                      setPopover(true);
                    });
                  }}
                  onStepQ={drag.stepQ}
                  onDragStart={(i, freeze) => {
                    if (i !== band) setPopover(false);
                    drag.onDragStart(i, freeze);
                  }}
                  onDrag={drag.onDrag}
                  onDragEnd={drag.onDragEnd}
                />
              )}
              htmlOverlay={(s) => {
                if (!open || band === null) return null;
                const h = bandHandles(
                  preset,
                  shown,
                  response.positions,
                  skippedIndexes(response.skipped, name),
                ).find((x) => x.index === band);
                if (h === undefined) return null;
                const row = `${prefix}.filters[${band}]`;
                return (
                  <BandPopover
                    ref={popoverBox}
                    band={band}
                    filter={drag.startFilter(band)}
                    preset={preset}
                    positions={response.positions}
                    anchor={handlePoint(drawn(h, drag.override), s)}
                    box={{ w: s.width, h: s.height }}
                    invalid={(field) => p.issues.some((x) => x.path === `${row}.${field}`)}
                    onType={(t) => void writePreset(queue, name, (x) => setFilterType(x, band, t))}
                    onStep={(field, v) => drag.write(band, { [field]: v })}
                    onCommit={(field, v) =>
                      writePreset(queue, name, (x) => setFilterNumber(x, band, field, v))
                    }
                    onChange={(f) => void writePreset(queue, name, f)}
                    onRemove={() => {
                      setSelection(null);
                      setPopover(false);
                      void writePreset(queue, name, (x) => removeFilter(x, band));
                    }}
                    onClose={() => closePopover(true)}
                  />
                );
              }}
            />
            <Legend entries={legend} />
          </div>
          <FilterTable
            {...p}
            preset={preset}
            positions={response.positions}
            skipped={response.skipped}
            band={band}
            from={selection?.from ?? "table"}
            onSelect={select}
            onRemoved={() => setSelection(null)}
          />
          <Btn
            disabled={refused !== null}
            title={refused ?? undefined}
            onClick={() =>
              void writePreset(queue, name, (x) => {
                const r = addFilter(x);
                return "next" in r ? r.next : x;
              })
            }
          >
            <Plus size={14} aria-hidden /> Add filter
          </Btn>
          {refused && <span className="ml-2 text-sm text-muted">{refused}</span>}
        </>
      )}
    </div>
  );
}

/** The selected preset's response, newest request wins; empty until the first answer. */
function useResponse(name: string, set: Values) {
  const r = useLatest(() => api.eqPresetResponse(name).then((full) => ({ name, full })), name, set);
  const full = r && r.name === name ? r.full : null;
  return {
    full,
    positions: full ? positionsOf(full.response) : [],
    skipped: full ? full.response.skipped : [],
  };
}

function NameInput(p: {
  name: string;
  set: Values;
  queue: EditQueue;
  select: (n: string) => void;
  locked: boolean;
}) {
  const others = presetNames(p.set).filter((n) => n !== p.name);
  return (
    <InlineEdit
      label="Rename preset"
      inputLabel="Preset name"
      value={p.name}
      locked={p.locked}
      problem={(t) => presetNameProblem(t, others)}
      textClass="font-mono"
      inputClass="w-48 font-mono"
      onSave={(to) =>
        p.queue
          .run((base) => {
            try {
              return renameEdit(base, p.name, to);
            } catch {
              return null;
            }
          })
          .then((ok) => {
            if (ok) p.select(to);
            return ok;
          })
      }
    />
  );
}

/**
 * Text shown read-only with a pencil; the pencil swaps it for an input with Cancel and Save.
 * Enter saves, Escape cancels. A refused value stays in the input with its problem.
 */
function InlineEdit(p: {
  label: string;
  inputLabel: string;
  value: string;
  placeholder?: string;
  locked: boolean;
  problem?: (text: string) => string | null;
  onSave: (text: string) => Promise<boolean>;
  textClass?: string;
  inputClass: string;
  /** Take the full row width (read-only text and input alike). */
  wide?: boolean;
}) {
  const [text, setText] = useState<string | null>(null);
  const input = useRef<HTMLInputElement>(null);
  const editing = text !== null;
  useEffect(() => {
    if (editing) input.current?.select();
  }, [editing]);
  const problem = text === null || text === p.value ? null : (p.problem?.(text) ?? null);
  const cancel = () => setText(null);
  const save = () => {
    if (text === null || p.locked) return;
    if (text === p.value) return cancel();
    if (problem) return;
    void p.onSave(text).then((ok) => {
      if (ok) setText(null);
    });
  };
  if (text === null) {
    return (
      <div className={`flex min-w-0 items-center gap-1 ${p.wide ? "w-full" : ""}`}>
        {p.value === "" ? (
          <span className="min-w-0 truncate text-muted">{p.placeholder}</span>
        ) : (
          <span className={`min-w-0 truncate ${p.textClass ?? ""}`}>{p.value}</span>
        )}
        <IconBtn label={p.label} disabled={p.locked} onClick={() => setText(p.value)}>
          <Pencil size={14} aria-hidden />
        </IconBtn>
      </div>
    );
  }
  return (
    <div className={p.wide ? "w-full" : ""}>
      <div className="flex items-center gap-1">
        <input
          ref={input}
          aria-label={p.inputLabel}
          disabled={p.locked}
          className={`${control} ${p.inputClass} ${problem ? DANGER : ""}`}
          value={text}
          onChange={(e) => setText(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter") {
              e.preventDefault();
              save();
            } else if (e.key === "Escape") {
              e.preventDefault();
              e.stopPropagation();
              cancel();
            }
          }}
        />
        <IconBtn label="Cancel" onClick={cancel}>
          <X size={14} aria-hidden />
        </IconBtn>
        <IconBtn label="Save" disabled={p.locked} onClick={save}>
          <Check size={14} aria-hidden />
        </IconBtn>
      </div>
      {problem && <span className="mt-1 block text-xs text-danger">{problem}</span>}
    </div>
  );
}

function IconBtn(p: {
  label: string;
  disabled?: boolean;
  onClick: () => void;
  children: ReactNode;
}) {
  return (
    <button
      type="button"
      title={p.label}
      aria-label={p.label}
      disabled={p.disabled}
      onClick={p.onClick}
      className="inline-flex size-7 shrink-0 items-center justify-center rounded-ant border border-transparent text-muted hover:border-line hover:text-primary disabled:cursor-not-allowed disabled:opacity-50"
    >
      {p.children}
    </button>
  );
}

// ---- filters --------------------------------------------------------------------------------

/** The selected band, linked between the plot and the table. */
interface SelectionProps {
  band: number | null;
  /** Where the selection came from; a selection from the plot scrolls its row into view. */
  from: "plot" | "table";
  onSelect: (i: number, from: "plot" | "table") => void;
  onRemoved: () => void;
}

function FilterTable(
  p: EditorProps &
    SelectionProps & {
      name: string;
      preset: PresetValue;
      positions: string[];
      skipped: string[];
    },
) {
  if (p.preset.filters.length === 0) return <p className="text-sm text-muted">No filters.</p>;
  return (
    <div className="relative overflow-x-auto">
      <table className="w-full min-w-[733px] table-fixed text-left text-sm">
        <colgroup>
          <col className="w-[29px]" />
          <col className="w-[104px]" />
          <col className="w-[134px]" />
          <col className="w-[134px]" />
          <col className="w-[134px]" />
          <col />
          <col className="w-[38px]" />
        </colgroup>
        <thead className="text-muted">
          <tr>
            <th className="px-1">#</th>
            <th className="px-1">Type</th>
            <th className="px-0.5">Freq Hz</th>
            <th className="px-0.5">Gain dB</th>
            <th className="px-0.5">Q</th>
            <th className="px-1">Channels</th>
            <th className="px-1">
              <span className="sr-only">Remove</span>
            </th>
          </tr>
        </thead>
        <tbody>
          {p.preset.filters.map((f, i) => (
            // biome-ignore lint/suspicious/noArrayIndexKey: filters have no identity beyond position
            <FilterRow key={i} {...p} i={i} filter={f} />
          ))}
        </tbody>
      </table>
    </div>
  );
}

function FilterRow(
  p: EditorProps &
    SelectionProps & {
      name: string;
      preset: PresetValue;
      positions: string[];
      skipped: string[];
      i: number;
      filter: PresetValue["filters"][number];
    },
) {
  const { name, i, queue, preset } = p;
  const selected = p.band === i;
  const rowRef = useRef<HTMLTableRowElement>(null);
  const scroll = selected && p.from === "plot";
  useEffect(() => {
    if (scroll) rowRef.current?.scrollIntoView({ block: "nearest", inline: "nearest" });
  }, [scroll]);
  const row = `eq.presets.${name}.filters[${i}]`;
  const change = (f: (x: PresetValue) => PresetValue) => void writePreset(queue, name, f);
  const messages = [
    ...under(p.issues, row).map((x) => x.message),
    ...errorsUnder(p.fieldErrors, row).map(([, m]) => m),
  ];
  const bad = (field: string) => p.issues.some((x) => x.path === `${row}.${field}`);
  const gain = hasGain(p.filter.type);
  const num = (field: NumberField, noun: string, placeholder?: string) => {
    const v = p.filter[field];
    const write = (to: number | null, key?: string) =>
      writePreset(queue, name, (x) => setFilterNumber(x, i, field, to), key);
    return (
      <StepperInput
        field={field}
        label={`${field} of filter ${i + 1}`}
        name={`${noun} of filter ${i + 1}`}
        value={typeof v === "number" ? v : null}
        placeholder={placeholder}
        invalid={bad(field)}
        wheel="focus"
        onStep={(to) => write(to, `${row}.${field}`)}
        onCommit={(to) => write(to)}
      />
    );
  };
  const view = channelsView(preset, i, p.positions);
  return (
    <>
      <tr
        ref={rowRef}
        className={`align-top ${selected ? "bg-primary-bg" : ""}`}
        onFocusCapture={() => p.onSelect(i, "table")}
      >
        <td className="px-1 py-1 text-muted">
          <button
            type="button"
            aria-label={`Select filter ${i + 1}`}
            onClick={() => p.onSelect(i, "table")}
            className="h-6 min-w-6 rounded-ant px-1 text-muted hover:text-fg"
          >
            {i + 1}
          </button>
        </td>
        <td className="px-1 py-1">
          <select
            aria-label={`Type of filter ${i + 1}`}
            className={`${control} ${bad("type") ? DANGER : ""}`}
            value={String(p.filter.type ?? "")}
            onChange={(e) => {
              const v = e.target.value;
              change((x) => setFilterType(x, i, v));
            }}
          >
            {!FILTER_TYPES.some((t) => t === p.filter.type) && (
              <option value={String(p.filter.type ?? "")}>{String(p.filter.type ?? "")}</option>
            )}
            {FILTER_TYPES.map((t) => (
              <option key={t}>{t}</option>
            ))}
          </select>
        </td>
        <td className="px-0.5 py-1">{num("freq_hz", "Frequency")}</td>
        <td className="px-0.5 py-1">
          {gain ? num("gain_db", "Gain") : <span title="No gain for this type">—</span>}
        </td>
        <td className="px-0.5 py-1">{num("q", "Q", "0.707")}</td>
        <td className="px-1 py-1">
          <ChannelToggles
            view={view}
            positions={p.positions}
            onAll={() => change((x) => setFilterChannels(x, i, null))}
            onToggle={(t) => change(() => t.next)}
            onRemoveUnknown={(tok) => change((x) => removeChannelToken(x, i, tok))}
          >
            {p.skipped.includes(row) && (
              <Tag tone="warning" title="This filter is invalid and left out of the curve">
                not in curve
              </Tag>
            )}
          </ChannelToggles>
        </td>
        <td className="px-1 py-1">
          <button
            type="button"
            aria-label={`Remove filter ${i + 1}`}
            title="Remove filter"
            onClick={() => {
              p.onRemoved();
              change((x) => removeFilter(x, i));
            }}
            className={`${control} h-7 px-1.5`}
          >
            <X size={14} aria-hidden />
          </button>
        </td>
      </tr>
      {messages.length > 0 && (
        <tr>
          <td />
          <td colSpan={6} className="px-1 pb-1 text-xs text-danger">
            {messages.join("; ")}
          </td>
        </tr>
      )}
    </>
  );
}
