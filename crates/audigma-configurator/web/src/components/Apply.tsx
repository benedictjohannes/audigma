import { Loader2, Play, Save as SaveIcon } from "lucide-react";
import { useEffect, useState } from "react";
import type {
  ApplyReportView,
  ConfigValue,
  ConflictView,
  DraftView,
  LiveApplied,
  LiveView,
  PreviewView,
  Resolution,
} from "../generated/types";
import { showValue } from "../lib/catalog";
import { ApiFailure, api } from "../lib/client";
import { reportEffect, TIER_EFFECT, TIER_TONE } from "../lib/live";
import { Btn } from "./Navbar";
import { Alert, Card, Tag } from "./ui";

const show = (v: ConfigValue | null) => (v === null ? "(unset)" : showValue(v));

/** What an apply changes: each key with its old and new value and how it takes effect. */
function Changes({ report }: { report: ApplyReportView }) {
  if (report.changes.length === 0)
    return <p className="text-muted">No changes: the daemon already runs this configuration.</p>;
  return (
    <ul className="divide-y divide-line-soft">
      {report.changes.map((c) => (
        <li key={c.key} className="flex flex-wrap items-center gap-x-3 gap-y-1 py-1.5">
          <code className="min-w-0 flex-1 basis-56 font-mono font-semibold">{c.key}</code>
          <span className="min-w-0 basis-56 font-mono text-muted">
            {show(c.old)} → {show(c.new)}
          </span>
          <Tag tone={TIER_TONE[c.tier]}>{TIER_EFFECT[c.tier]}</Tag>
        </li>
      ))}
    </ul>
  );
}

/** What the running configuration has that the config file does not: `key: file → running`, up
 * to `limit` rows, or why there is nothing to compare with. Nothing when the file holds it. */
export function UnsavedKeys({ live, limit }: { live: LiveView; limit: number }) {
  if (live.file_issue !== null) return <Alert kind="warning">{live.file_issue}</Alert>;
  if (live.unsaved_keys.length === 0) return null;
  const rest = live.unsaved_keys.length - limit;
  return (
    <ul className="font-mono">
      {live.unsaved_keys.slice(0, limit).map((c) => (
        <li key={c.key}>
          <span className="font-semibold">{c.key}</span>: {show(c.old)} → {show(c.new)}
        </li>
      ))}
      {rest > 0 && <li className="text-muted">and {rest} more</li>}
    </ul>
  );
}

function Pending({ keys }: { keys: string[] }) {
  if (keys.length === 0) return null;
  return (
    <Alert kind="info" label="Waiting for a restart:">
      <code className="font-mono">{keys.join(", ")}</code>. The new value is kept and saved, but the
      daemon keeps running with the old one until it is restarted.
    </Alert>
  );
}

const SIDE: Record<string, { text: string; tone: "primary" | "warning" | "danger" }> = {
  mine: { text: "mine", tone: "primary" },
  theirs: { text: "theirs", tone: "warning" },
  both: { text: "both", tone: "danger" },
};

/** The cost of one way out of a conflict, or why it cannot be taken. */
function Cost({ p }: { p: PreviewView }) {
  if (p.error) return <Alert kind="error">{p.error.error}</Alert>;
  if (!p.report) return null;
  return (
    <p className="text-muted">
      {p.report.changes.length} {p.report.changes.length === 1 ? "change" : "changes"};{" "}
      {reportEffect(p.report)}.
    </p>
  );
}

function ConflictPanel(p: {
  conflict: ConflictView;
  busy: boolean;
  disabled: boolean;
  onResolve: (action: Resolution, save: boolean) => void;
}) {
  const { conflict: c } = p;
  const [save, setSave] = useState(false);
  const theirsOnly = c.rows.filter((r) => r.changed_by === "theirs").map((r) => r.key);
  const off = p.busy || p.disabled;
  return (
    <div className="space-y-3">
      <Alert kind="warning" label="The running configuration changed since you loaded it.">
        Another configurator, <code className="font-mono">audigma config apply</code> or a signal
        applied changes (now revision {c.revision}). Nothing of yours was applied. These keys
        differ:
      </Alert>
      <Card className="overflow-auto p-0">
        <table className="w-full border-collapse text-left">
          <thead>
            <tr className="border-b border-line-soft text-muted">
              <th className="px-3 py-1.5 font-semibold">Key</th>
              <th className="px-3 py-1.5 font-semibold">When loaded</th>
              <th className="px-3 py-1.5 font-semibold">Running now</th>
              <th className="px-3 py-1.5 font-semibold">Mine</th>
              <th className="px-3 py-1.5 font-semibold">Changed by</th>
            </tr>
          </thead>
          <tbody>
            {c.rows.map((r) => (
              <tr key={r.key} className="border-b border-line-soft last:border-0">
                <td className="px-3 py-1.5 font-mono font-semibold">{r.key}</td>
                <td className="px-3 py-1.5 font-mono">{show(r.base)}</td>
                <td className="px-3 py-1.5 font-mono">{show(r.theirs)}</td>
                <td className="px-3 py-1.5 font-mono">{show(r.mine)}</td>
                <td className="px-3 py-1.5">
                  <Tag tone={SIDE[r.changed_by]?.tone}>{SIDE[r.changed_by]?.text}</Tag>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </Card>

      <Card className="space-y-2 p-4">
        <h2 className="text-base font-semibold">Merge</h2>
        <p className="text-muted">
          Take the running configuration and put my changes on top. Where we both changed a key,
          mine wins; keys only the others changed are kept.
        </p>
        <Cost p={c.merge} />
        <Btn
          primary
          disabled={off || c.merge.error !== null}
          onClick={() => p.onResolve("merge", save)}
        >
          Merge and apply
        </Btn>
      </Card>
      <Card className="space-y-2 p-4">
        <h2 className="text-base font-semibold">Overwrite</h2>
        <p className="text-muted">
          Apply my draft as it is. This also reverts what the others changed
          {theirsOnly.length > 0 ? (
            <>
              : <code className="font-mono">{theirsOnly.join(", ")}</code>
            </>
          ) : (
            " (nothing they changed outside my keys)"
          )}
          .
        </p>
        <Cost p={c.overwrite} />
        <Btn
          disabled={off || c.overwrite.error !== null}
          onClick={() => p.onResolve("overwrite", save)}
        >
          Overwrite
        </Btn>
      </Card>
      <Card className="space-y-2 p-4">
        <h2 className="text-base font-semibold">Discard my changes</h2>
        <p className="text-muted">Reload the running configuration and drop what I changed.</p>
        <Btn danger disabled={off} onClick={() => p.onResolve("discard", false)}>
          Discard my changes
        </Btn>
      </Card>
      <label className="flex items-center gap-2">
        <input type="checkbox" checked={save} onChange={(e) => setSave(e.target.checked)} />
        Also write the daemon's config file after a merge or an overwrite (closes the configurator)
      </label>
    </div>
  );
}

/** Live mode's replacement of the Save page: the cost of applying, then Apply / Apply & Save. */
export function ApplyPage(p: {
  draft: DraftView;
  hasErrors: boolean;
  stopped: boolean;
  locked: boolean;
  /** The last apply or resolution in this session. */
  last: LiveApplied | null;
  onApplied: (r: LiveApplied) => void;
  /** Re-reads the draft (a refused apply leaves a conflict on it). */
  onRefresh: () => void;
  onFailure: (e: unknown) => void;
}) {
  const live = p.draft.live;
  const [preview, setPreview] = useState<ApplyReportView | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const { onRefresh } = p;
  const sig = JSON.stringify(p.draft.values);
  const revision = live?.revision;
  const conflicted = live?.conflict != null;

  // The dry run, whenever the draft or the daemon's revision changes.
  // biome-ignore lint/correctness/useExhaustiveDependencies: the signature and revision trigger the dry run
  useEffect(() => {
    if (p.stopped || conflicted || p.hasErrors) {
      setPreview(null);
      setErr(null);
      return;
    }
    let current = true;
    setPreview(null);
    api.livePreview().then(
      (r) => {
        if (!current) return;
        setPreview(r);
        setErr(null);
      },
      (e) => {
        if (!current) return;
        setPreview(null);
        if (e instanceof ApiFailure && e.status === 409) return onRefresh();
        setErr(e instanceof Error ? e.message : String(e));
      },
    );
    return () => {
      current = false;
    };
  }, [sig, revision, conflicted, p.hasErrors, p.stopped, onRefresh]);

  if (!live) return <Alert kind="error">This configurator is not attached to a daemon.</Alert>;

  const run = async (call: () => Promise<LiveApplied>) => {
    setBusy(true);
    try {
      p.onApplied(await call());
    } catch (e) {
      if (e instanceof ApiFailure && e.status === 409) onRefresh();
      else if (e instanceof ApiFailure && e.status === 0) p.onFailure(e);
      else setErr(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const saved = p.last?.saved ?? null;
  if (saved) {
    return (
      <Alert
        kind="success"
        label={saved.unchanged ? "Applied; the file was current." : "Applied and saved."}
      >
        <code className="font-mono">{saved.path}</code>
        {saved.backup && (
          <>
            {" "}
            The previous file was kept as <code className="font-mono">{saved.backup}</code>.
          </>
        )}{" "}
        The configurator has closed; you can close this tab.
      </Alert>
    );
  }

  const off = busy || p.stopped || p.locked;
  const last = p.last?.report && !p.last.report.dry_run ? p.last.report : null;
  return (
    <div className="space-y-3">
      {last && (
        <Alert kind="success" label="Applied.">
          {last.changes.length === 0
            ? "The daemon already ran this configuration."
            : `${last.changes.length} ${last.changes.length === 1 ? "change" : "changes"}; ${reportEffect(last)}.`}{" "}
          Revision {last.revision}.
        </Alert>
      )}
      {err && <Alert kind="error">{err}</Alert>}
      {live.conflict ? (
        <ConflictPanel
          conflict={live.conflict}
          busy={busy}
          disabled={p.stopped || p.locked}
          onResolve={(action, save) =>
            void run(() => api.resolve({ action, save: save && action !== "discard" }))
          }
        />
      ) : (
        <>
          <Card className="space-y-2 p-4">
            <h2 className="flex flex-wrap items-center gap-2 text-base font-semibold">
              Apply to the running daemon
              <Tag>revision {live.revision}</Tag>
              {live.unsaved ? (
                <Tag tone="warning">running configuration not saved</Tag>
              ) : (
                <Tag tone="success">matches the config file</Tag>
              )}
            </h2>
            <p className="text-muted">
              The daemon takes each change the least disruptive way it allows. Editing{" "}
              <code className="font-mono">{p.draft.path}</code>.
              {live.auto.enabled &&
                " Auto-apply is on: the list below is what it held back (devices would be reopened) or could not apply."}
            </p>
            {p.hasErrors && (
              <Alert kind="error">Fix the errors before applying; see the review page.</Alert>
            )}
            {live.file_issue === null && live.unsaved_keys.length > 0 && (
              <h3 className="font-semibold">Not in the config file:</h3>
            )}
            <UnsavedKeys live={live} limit={8} />
            {!p.hasErrors && !preview && !err && (
              <p className="flex items-center gap-2 text-muted">
                <Loader2 size={14} className="animate-spin" aria-hidden /> Checking what would
                change…
              </p>
            )}
            {preview && (
              <>
                <Changes report={preview} />
                {preview.changes.length > 0 && (
                  <p>
                    <strong>Cost:</strong> {reportEffect(preview)}.
                  </p>
                )}
                <Pending keys={preview.pending_restart} />
              </>
            )}
            {!preview && <Pending keys={live.pending_restart} />}
          </Card>
          <div className="flex flex-wrap gap-2">
            <Btn
              primary
              disabled={off || p.hasErrors || !preview || preview.changes.length === 0}
              onClick={() => void run(api.apply)}
            >
              <Play size={14} aria-hidden /> Apply
            </Btn>
            <Btn disabled={off || p.hasErrors || !preview} onClick={() => void run(api.applySave)}>
              <SaveIcon size={14} aria-hidden /> Apply &amp; Save
            </Btn>
          </div>
          <p className="text-muted">
            <strong>Apply</strong> changes what the daemon runs now and keeps this page open; the
            config file is not touched, and what you applied keeps running after you quit.{" "}
            <strong>Apply &amp; Save</strong> also writes the daemon's config file and then closes
            the configurator.
          </p>
        </>
      )}
    </div>
  );
}
