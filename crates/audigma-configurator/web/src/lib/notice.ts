import type { LiveView } from "../generated/types";
import { reportEffect } from "./live";

/** Why the server is gone: the user quit, a save closed it, or it vanished (Ctrl+C, crash, daemon gone). */
export type StopReason = "quit" | "saved" | "gone";

/** The one message the sticky header shows. */
export type Notice =
  | { kind: "stopped"; reason: Exclude<StopReason, "saved"> }
  | { kind: "saved"; title: string }
  | { kind: "conflict" }
  | { kind: "skipped"; reason: string }
  | { kind: "held"; keys: string[] }
  | { kind: "applied"; keys: string[]; effect: string; revision: number };

/**
 * Picks the header's message, most important first: stopped or saved, conflict, skipped, held, applied.
 * A stopped page says only that: nothing else on it can be acted on, and an "Applied" line would
 * suggest the page is still attached. The Apply page lists held changes and shows the conflict
 * itself, so it gets neither. Transient errors are not notices; they show in the page body.
 * An unsaved running configuration is not one either: Save carries a dot for it.
 */
export function headerNotice(p: {
  stopped: StopReason | null;
  /** The headline of the save that closed the server (used when `stopped` is `saved`). */
  savedTitle: string;
  live: LiveView | null;
  onApplyPage: boolean;
}): Notice | null {
  if (p.stopped === "saved") return { kind: "saved", title: p.savedTitle };
  if (p.stopped) return { kind: "stopped", reason: p.stopped };
  const { live } = p;
  if (!live) return null;
  if (live.conflict) return p.onApplyPage ? null : { kind: "conflict" };
  if (!live.auto.enabled) return null;
  const last = live.auto.last;
  if (last?.state === "skipped") return { kind: "skipped", reason: last.error.error };
  if (p.onApplyPage) return null;
  if (live.held.length > 0) return { kind: "held", keys: live.held.map((c) => c.key) };
  if (last?.state === "applied" && last.report.changes.length > 0) {
    return {
      kind: "applied",
      keys: last.report.changes.map((c) => c.key),
      effect: reportEffect(last.report),
      revision: last.report.revision,
    };
  }
  return null;
}
