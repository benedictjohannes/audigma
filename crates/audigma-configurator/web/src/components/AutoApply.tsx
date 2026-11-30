import { Loader2 } from "lucide-react";
import { Switch } from "./ui";

/** Auto-apply's switch, with a spinner while an edit is on its way to the daemon. */
export function AutoApply(p: {
  enabled: boolean;
  /** An edit or the toggle is being sent, or an auto-apply waits for the edits to settle. */
  busy: boolean;
  disabled: boolean;
  onToggle: (enabled: boolean) => void;
}) {
  return (
    <div className="flex items-center gap-2">
      <Switch
        id="auto-apply"
        label="Auto-apply"
        checked={p.enabled}
        onChange={(v) => !p.disabled && p.onToggle(v)}
      />
      <label htmlFor="auto-apply" className="whitespace-nowrap text-xs text-muted">
        Auto-apply
      </label>
      {p.busy && (
        <Loader2 size={14} className="animate-spin text-muted" role="img" aria-label="Applying" />
      )}
    </div>
  );
}
