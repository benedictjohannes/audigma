import type { LiveView } from "../generated/types";
import { reportEffect } from "../lib/live";
import { Btn } from "./Navbar";
import { Alert } from "./ui";

/** "a, b, c and 2 more": up to three keys, then the count of the rest. */
export function keyList(keys: string[]): string {
  if (keys.length <= 3) return keys.join(", ");
  const rest = keys.length - 3;
  return `${keys.slice(0, 3).join(", ")} and ${rest} more`;
}

/**
 * What the last automatic apply left to say, under the navbar: a conflict, a refusal, changes
 * that wait for an explicit Apply, or what was applied. It stays until the next edit changes
 * the answer; when there is nothing to say it takes no room, so the form does not move.
 * An unsaved running configuration is not shown here: Save carries a dot for it.
 */
export function LiveStrip(p: {
  live: LiveView;
  /** The Apply page lists held changes and shows the conflict itself. */
  onApplyPage: boolean;
  disabled: boolean;
  onApplyHeld: () => void;
  onResolve: () => void;
  onDetails: () => void;
}) {
  const { live } = p;
  const last = live.auto.last;
  let alert: React.ReactNode = null;

  if (live.conflict) {
    if (!p.onApplyPage) {
      alert = (
        <Alert kind="warning" label="The running configuration changed.">
          <span className="inline-flex flex-wrap items-center gap-2">
            Auto-apply and Apply are paused until you choose how to continue.
            <Btn onClick={p.onResolve} disabled={p.disabled}>
              Resolve…
            </Btn>
          </span>
        </Alert>
      );
    }
  } else if (live.auto.enabled) {
    if (last?.state === "skipped") {
      alert = (
        <Alert kind="warning" label="Not applied:">
          <span title={last.error.error}>
            {last.error.error.replace(/\.$/, "")}. Nothing changed; the next edit tries again.
          </span>
        </Alert>
      );
    } else if (live.held.length > 0 && !p.onApplyPage) {
      const n = live.held.length;
      alert = (
        <Alert kind="warning" label={n === 1 ? "1 change waits:" : `${n} changes wait:`}>
          <span className="inline-flex flex-wrap items-center gap-2">
            <span>
              <code className="font-mono">{keyList(live.held.map((c) => c.key))}</code>. Applying{" "}
              {n === 1 ? "it" : "them"} reopens the devices.
            </span>
            <Btn primary onClick={p.onApplyHeld} disabled={p.disabled}>
              Apply held
            </Btn>
            <Btn onClick={p.onDetails} disabled={p.disabled}>
              Details
            </Btn>
          </span>
        </Alert>
      );
    } else if (last?.state === "applied" && last.report.changes.length > 0 && !p.onApplyPage) {
      alert = (
        <Alert kind="success" label="Applied:">
          <code className="font-mono">{keyList(last.report.changes.map((c) => c.key))}</code>,{" "}
          {reportEffect(last.report)} (revision {last.report.revision}).
        </Alert>
      );
    }
  }

  if (!alert) return null;
  return (
    <div className="border-t border-line-soft">
      <div className="mx-auto max-w-6xl px-4 py-2">{alert}</div>
    </div>
  );
}
