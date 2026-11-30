import { useMemo, useState } from "react";
import { FieldRow, type FormProps } from "./Form";
import { Alert } from "./ui";

export type EqPageProps = Omit<FormProps, "controls" | "onReview" | "onSave" | "onEq">;

const PATHS = ["eq.enabled", "eq.primary", "eq.overlay"];

/** The equalizer page: the enable switch and the two preset slots, as in the form. */
export function EqPage(fp: EqPageProps) {
  const { catalog } = fp;
  const resolved = useMemo(() => catalog.resolved(fp.set), [catalog, fp.set]);
  const [expanded, setExpanded] = useState<string | null>(null);
  const fields = PATHS.flatMap((p) => catalog.field(p) ?? []);
  return (
    <fieldset disabled={fp.locked !== null} className="space-y-3">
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
    </fieldset>
  );
}
