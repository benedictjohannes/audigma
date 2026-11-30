import type {
  ApplyReportView,
  ApplyTier,
  LiveApplied,
  LiveView,
  SaveResponse,
} from "../generated/types";

/** What a change of a key costs a running daemon, in the words `audigma config apply` uses. */
export const TIER_EFFECT: Record<ApplyTier, string> = {
  live: "applies live",
  rebuild: "short gap, devices kept",
  session: "devices reopened",
  restart: "saved only: needs restart",
  none: "not used by the daemon",
};

/** The same, short enough for a chip next to a key. */
export const TIER_CHIP: Record<ApplyTier, string> = {
  live: "live",
  rebuild: "short gap",
  session: "reopens devices",
  restart: "needs restart",
  none: "ignored",
};

export type TierTone = "default" | "primary" | "success" | "warning" | "danger";

export const TIER_TONE: Record<ApplyTier, TierTone> = {
  live: "success",
  rebuild: "primary",
  session: "warning",
  restart: "danger",
  none: "default",
};

/** What the apply as a whole costs, from the dry run (or the apply's own report). */
export function reportEffect(r: ApplyReportView): string {
  if (r.applied === null) return "nothing that runs changes";
  const how = TIER_EFFECT[r.applied];
  return r.deferred ? `${how}, once the daemon resumes` : how;
}

/** `a, b, c and 2 more`: up to three keys, then the count of the rest. */
export function keyList(keys: string[]): string {
  const rest = keys.length - 3;
  const shown = keys.slice(0, 3).join(", ");
  return rest > 0 ? `${shown} and ${rest} more` : shown;
}

/** Why the running configuration is not saved, as the Save dot's tooltip says it. */
export function unsavedTitle(live: LiveView): string {
  if (live.file_issue !== null) return live.file_issue;
  if (live.unsaved_keys.length === 0) return "The running configuration is not saved";
  return `Not saved: ${keyList(live.unsaved_keys.map((c) => c.key))}`;
}

/** The headline of a finished save: from an Apply & Save, or from the file Save page. */
export function savedTitle(applied: LiveApplied | null, saved: SaveResponse | null): string {
  if (applied?.saved) {
    return applied.saved.unchanged ? "Applied; the file was current." : "Applied and saved.";
  }
  if (saved)
    return saved.unchanged ? "Nothing to write." : saved.created ? "Created the file." : "Saved.";
  return "Saved.";
}

/**
 * Fetches a fresh draft view for the page and applies it unless an edit of this page got in the
 * way: skipped while an edit is in flight, and dropped when one started after the fetch was
 * issued (its own answer is newer). `edits` counts edits started.
 */
export async function refetchUnlessStale<T>(
  edits: { current: number },
  sending: () => boolean,
  fetch: () => Promise<T>,
  apply: (view: T) => void,
): Promise<void> {
  if (sending()) return;
  const issued = edits.current;
  const view = await fetch();
  if (edits.current === issued && !sending()) apply(view);
}
