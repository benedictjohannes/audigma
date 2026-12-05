import { useEffect, useMemo, useRef, useState } from "react";
import type { EqLayout } from "../generated/types";
import { api } from "../lib/client";
import {
  type ChannelView,
  createEditQueue,
  fallbackView,
  pickSelection,
  positionsOf,
  preampText,
  previewCurves,
  previewLegend,
} from "../lib/eq";
import { usePageArg } from "../lib/route";
import { PresetChips, PresetEditor, PresetsHeader } from "./EqEditor";
import { ChannelViewToggle, EqPlot, Legend, useLatest } from "./EqPlot";
import { FieldRow, type FormProps } from "./Form";
import { Alert, Tag } from "./ui";

export type EqPageProps = Omit<
  FormProps,
  "controls" | "onReview" | "onSave" | "onEq" | "onConvolution"
>;

const PATHS = ["eq.enabled", "eq.primary", "eq.overlay"];

/** The equalizer page: the enable switch and the two preset slots, as in the form. */
export function EqPage(fp: EqPageProps) {
  const { catalog } = fp;
  const resolved = useMemo(() => catalog.resolved(fp.set), [catalog, fp.set]);
  const [expanded, setExpanded] = useState<string | null>(null);
  const [chosen, setChosen] = usePageArg("eq");
  const selected = pickSelection(fp.set, chosen);
  // The URL always names the effective selection: a stale name or a bare `#/eq` is replaced.
  // biome-ignore lint/correctness/useExhaustiveDependencies: `setChosen` is stable per page
  useEffect(() => {
    if (selected !== null && selected !== chosen) setChosen(selected);
  }, [selected, chosen]);
  const live = useRef({ set: fp.set, edit: fp.edit });
  live.current = { set: fp.set, edit: fp.edit };
  const queue = useMemo(
    () =>
      createEditQueue(
        (s, u) => live.current.edit(s, u),
        () => live.current.set,
      ),
    [],
  );
  // biome-ignore lint/correctness/useExhaustiveDependencies: a new draft means the render holds the accepted edits
  useEffect(() => queue.rendered(), [queue, fp.set]);
  // The graphical band layouts are static: fetched once, null until they arrive.
  const [layouts, setLayouts] = useState<EqLayout[] | null>(null);
  useEffect(() => {
    let live = true;
    api.eqLayouts().then(
      (r) => live && setLayouts(r.layouts),
      () => undefined,
    );
    return () => {
      live = false;
    };
  }, []);
  const ep = {
    set: fp.set,
    issues: fp.issues,
    fieldErrors: fp.fieldErrors,
    queue,
    selected,
    select: setChosen,
    locked: fp.locked !== null,
    layouts,
  };
  const fields = PATHS.flatMap((p) => catalog.field(p) ?? []);
  return (
    <fieldset disabled={fp.locked !== null} className="min-w-0 space-y-3">
      <h2 className="px-1 text-base font-semibold">Equalizer presets</h2>
      {fp.locked && <Alert kind="info">{fp.locked}</Alert>}
      <ul className="space-y-2">
        {fields.map((f) => (
          <FieldRow
            key={f.path}
            f={f}
            depth={0}
            hidden={null}
            required={false}
            expanded={expanded === f.path}
            onExpand={(o) => setExpanded(o ? f.path : null)}
            fp={fp}
            resolved={resolved}
            issues={fp.issues.filter((i) => i.path === f.path)}
            findings={fp.findings.filter((x) => x.path === f.path)}
          />
        ))}
      </ul>
      <Preview set={fp.set} />
      <PresetsHeader {...ep} />
      <PresetChips {...ep} />
      {selected === null ? (
        <p className="px-1 text-sm text-muted">No presets yet.</p>
      ) : (
        <PresetEditor key={selected} {...ep} name={selected} />
      )}
    </fieldset>
  );
}

/** What is selected now (primary, overlay, combined), refetched on every draft change. */
function Preview(p: { set: FormProps["set"] }) {
  const current = useLatest(() => api.eqCurrent(), "", p.set);
  const [view, setView] = useState<ChannelView>("all");
  const combined = current?.combined ?? null;
  const positions = combined ? positionsOf(combined) : [];
  const shown = fallbackView(view, positions);
  const bypassed = current !== null && !current.enabled;
  return (
    <section className="space-y-1 rounded-ant border border-line-soft bg-card p-3">
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
        <h3 className="text-sm font-semibold">Now selected</h3>
        {bypassed && <Tag tone="warning">bypassed</Tag>}
        <ChannelViewToggle positions={positions} view={shown} onChange={setView} />
        {current && combined && (
          <span className="text-sm text-muted">
            {preampText(combined.preamp_db, current.preamp_rate_hz)}
          </span>
        )}
      </div>
      <EqPlot
        freqs={current?.freqs_hz ?? []}
        curves={current ? previewCurves(current, shown) : []}
        height={180}
        greyed={bypassed}
        message={current && combined === null ? "No preset selected" : undefined}
        ariaLabel={combined ? "Frequency response of the selected presets" : "No preset selected"}
      />
      {current && <Legend entries={previewLegend(current, shown)} greyed={bypassed} />}
    </section>
  );
}
