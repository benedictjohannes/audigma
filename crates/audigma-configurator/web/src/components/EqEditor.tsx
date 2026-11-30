import { Plus, X } from "lucide-react";
import { type ReactNode, useEffect, useRef, useState } from "react";
import type { Issue } from "../generated/types";
import type { Values } from "../lib/catalog";
import { api } from "../lib/client";
import {
  addFilter,
  addFilterRefusal,
  channelsView,
  type DraftEdit,
  deleteBlocker,
  type EditQueue,
  errorsUnder,
  FILTER_TYPES,
  hasGain,
  type NumberField,
  type PresetValue,
  parseNumberText,
  positionColor,
  positionsOf,
  presetNameProblem,
  presetNames,
  presetTable,
  presetValue,
  removeChannelToken,
  removeFilter,
  renameEdit,
  setAsButtons,
  setDescription,
  setFilterNumber,
  setFilterType,
  slotChips,
  under,
  uniqueName,
} from "../lib/eq";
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

export function PresetChips(p: EditorProps) {
  const names = presetNames(p.set);
  const [primary, overlay] = slotChips(p.set, p.selected);
  const add = () => {
    let made = "";
    void p.queue
      .run((base) => {
        made = uniqueName("preset", presetNames(base));
        return {
          set: { [`eq.presets.${made}`]: presetTable({ description: null, filters: [] }) },
          unset: [],
        };
      })
      .then((ok) => ok && p.select(made));
  };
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
      <Chip onClick={add}>
        <Plus size={14} aria-hidden /> Add
      </Chip>
    </div>
  );
}

// ---- editor ---------------------------------------------------------------------------------

/** Sends a change of one preset, built from the value the queue last accepted. */
function writePreset(queue: EditQueue, name: string, f: (p: PresetValue) => PresetValue) {
  return queue.run((base) => {
    const table = base["eq.presets"];
    if (typeof table !== "object" || table === null || !(name in table)) return null;
    return {
      set: { [`eq.presets.${name}`]: presetTable(f(presetValue(base, name))) },
      unset: [],
    };
  });
}

export function PresetEditor(p: EditorProps & { name: string }) {
  const { name, set, queue } = p;
  const prefix = `eq.presets.${name}`;
  const preset = presetValue(set, name);
  const response = useResponse(name, set);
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
  return (
    <div className="space-y-3 rounded-ant border border-line-soft bg-card p-3">
      <div className="flex flex-wrap items-center gap-2">
        <NameInput name={name} set={set} queue={queue} select={p.select} />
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
        <fieldset className="ml-auto flex items-center gap-1 border-0 p-0">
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
      <TextCommit
        label="Description"
        value={preset.description ?? ""}
        onCommit={(t) => void writePreset(queue, name, (x) => setDescription(x, t))}
      />
      {top.map((m) => (
        <Alert key={m} kind="error">
          {m}
        </Alert>
      ))}
      <FilterTable
        {...p}
        preset={preset}
        positions={response.positions}
        skipped={response.skipped}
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
    </div>
  );
}

/** Positions and skipped filters of the selected preset's response; the newest request wins. */
function useResponse(name: string, set: Values) {
  const [r, setR] = useState<{ name: string; positions: string[]; skipped: string[] } | null>(null);
  const latest = useRef(0);
  // biome-ignore lint/correctness/useExhaustiveDependencies: a new draft refetches the curve
  useEffect(() => {
    const id = ++latest.current;
    api
      .eqPresetResponse(name)
      .then((x) => {
        if (id === latest.current)
          setR({
            name,
            positions: positionsOf(x.response),
            skipped: x.response.skipped,
          });
      })
      .catch(() => undefined);
  }, [name, set]);
  return r && r.name === name ? r : { positions: [], skipped: [] };
}

function NameInput(p: {
  name: string;
  set: Values;
  queue: EditQueue;
  select: (n: string) => void;
}) {
  const [text, setText] = useState<string | null>(null);
  const shown = text ?? p.name;
  const others = presetNames(p.set).filter((n) => n !== p.name);
  const problem = text === null || text === p.name ? null : presetNameProblem(text, others);
  const commit = () => {
    if (text === null || text === p.name || problem) return;
    const to = text;
    void p.queue
      .run((base) => {
        try {
          return renameEdit(base, p.name, to);
        } catch {
          return null;
        }
      })
      .then((ok) => {
        if (ok) {
          p.select(to);
          setText(null);
        }
      });
  };
  return (
    <div className="flex flex-col">
      <input
        aria-label="Preset name"
        className={`${control} w-48 font-mono ${problem ? DANGER : ""}`}
        value={shown}
        onChange={(e) => setText(e.target.value)}
        onBlur={commit}
        onKeyDown={(e) => {
          if (e.key === "Enter") commit();
          if (e.key === "Escape") setText(null);
        }}
      />
      {problem && <span className="mt-1 text-xs text-danger">{problem}</span>}
    </div>
  );
}

/** A text input that commits on Enter/blur and keeps what is typed until then. */
function TextCommit(p: { label: string; value: string; onCommit: (t: string) => void }) {
  const [text, setText] = useState<string | null>(null);
  const commit = () => {
    if (text !== null && text !== p.value) p.onCommit(text);
    setText(null);
  };
  return (
    <input
      aria-label={p.label}
      placeholder={p.label}
      className={`${control} w-full`}
      value={text ?? p.value}
      onChange={(e) => setText(e.target.value)}
      onBlur={commit}
      onKeyDown={(e) => {
        if (e.key === "Enter") commit();
        if (e.key === "Escape") setText(null);
      }}
    />
  );
}

// ---- filters --------------------------------------------------------------------------------

function FilterTable(
  p: EditorProps & {
    name: string;
    preset: PresetValue;
    positions: string[];
    skipped: string[];
  },
) {
  if (p.preset.filters.length === 0) return <p className="text-sm text-muted">No filters.</p>;
  return (
    <table className="w-full text-left text-sm">
      <thead className="text-muted">
        <tr>
          <th className="px-1">#</th>
          <th className="px-1">Type</th>
          <th className="px-1">Freq Hz</th>
          <th className="px-1">Gain dB</th>
          <th className="px-1">Q</th>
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
  );
}

function FilterRow(
  p: EditorProps & {
    name: string;
    preset: PresetValue;
    positions: string[];
    skipped: string[];
    i: number;
    filter: PresetValue["filters"][number];
  },
) {
  const { name, i, queue, preset } = p;
  const row = `eq.presets.${name}.filters[${i}]`;
  const change = (f: (x: PresetValue) => PresetValue) => void writePreset(queue, name, f);
  const messages = [
    ...under(p.issues, row).map((x) => x.message),
    ...errorsUnder(p.fieldErrors, row).map(([, m]) => m),
  ];
  const bad = (field: string) => p.issues.some((x) => x.path === `${row}.${field}`);
  const gain = hasGain(p.filter.type);
  const num = (field: NumberField, placeholder?: string) => (
    <NumberCell
      label={`${field} of filter ${i + 1}`}
      value={typeof p.filter[field] === "number" ? String(p.filter[field]) : ""}
      placeholder={placeholder}
      invalid={bad(field)}
      onCommit={(v) => change((x) => setFilterNumber(x, i, field, v))}
    />
  );
  const view = channelsView(preset, i, p.positions);
  return (
    <>
      <tr className="align-top">
        <td className="px-1 py-1 text-muted">{i + 1}</td>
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
        <td className="px-1 py-1">{num("freq_hz")}</td>
        <td className="px-1 py-1">
          {gain ? num("gain_db") : <span title="No gain for this type">—</span>}
        </td>
        <td className="px-1 py-1">{num("q", "0.707")}</td>
        <td className="px-1 py-1">
          <div className="flex flex-wrap items-center gap-1">
            <button
              type="button"
              aria-pressed={view.all}
              onClick={() => change((x) => ({ ...x, filters: setAll(x, i) }))}
              className={`${control} h-7 px-2 ${view.all ? "border-primary bg-primary-bg text-primary" : ""}`}
            >
              All
            </button>
            {view.toggles.map((t) => (
              <button
                key={t.position}
                type="button"
                aria-pressed={t.checked}
                disabled={t.disabled !== null}
                title={t.disabled ?? undefined}
                onClick={() => change(() => t.next)}
                className={`${control} h-7 px-2 ${t.checked ? "bg-primary-bg" : ""}`}
                style={{ borderColor: positionColor(p.positions, t.position) }}
              >
                {t.position}
              </button>
            ))}
            {view.unknown.map((tok) => (
              <button
                key={tok}
                type="button"
                title={`${tok} is not a channel of this setup; remove it`}
                aria-label={`Remove unknown channel ${tok}`}
                onClick={() => change((x) => removeChannelToken(x, i, tok))}
                className="inline-flex h-7 items-center gap-1 rounded-sm border border-danger bg-danger-bg px-2 text-danger"
              >
                {tok} <X size={12} aria-hidden />
              </button>
            ))}
            {p.skipped.includes(row) && (
              <Tag tone="warning" title="This filter is invalid and left out of the curve">
                not in curve
              </Tag>
            )}
          </div>
        </td>
        <td className="px-1 py-1">
          <button
            type="button"
            aria-label={`Remove filter ${i + 1}`}
            title="Remove filter"
            onClick={() => change((x) => removeFilter(x, i))}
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

/** Channels back to "all": the key is dropped. */
function setAll(x: PresetValue, i: number) {
  return x.filters.map((f, j) => {
    if (j !== i) return f;
    const { channels: _drop, ...rest } = f;
    return rest;
  });
}

function NumberCell(p: {
  label: string;
  value: string;
  placeholder?: string;
  invalid: boolean;
  onCommit: (v: number | null) => void;
}) {
  const [text, setText] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const commit = () => {
    if (text === null) return;
    const r = parseNumberText(text);
    if ("error" in r) return setError(r.error);
    setError(null);
    setText(null);
    const was = p.value === "" ? null : Number(p.value);
    if (r.value !== was) p.onCommit(r.value);
  };
  return (
    <div className="flex flex-col">
      <input
        aria-label={p.label}
        inputMode="decimal"
        placeholder={p.placeholder}
        className={`${control} w-24 font-mono ${p.invalid || error ? DANGER : ""}`}
        value={text ?? p.value}
        onChange={(e) => setText(e.target.value)}
        onBlur={commit}
        onKeyDown={(e) => {
          if (e.key === "Enter") commit();
          if (e.key === "Escape") {
            setText(null);
            setError(null);
          }
        }}
      />
      {error && <span className="text-xs text-danger">{error}</span>}
    </div>
  );
}
