import { keyList } from "../lib/live";
import type { Notice } from "../lib/notice";
import { Btn } from "./Navbar";
import { Alert } from "./ui";

/**
 * The header's single message (see `headerNotice` for the priority). It stays until the answer
 * changes; with nothing to say it takes no room, so the form does not move.
 */
export function HeaderNotice(p: {
  notice: Notice | null;
  disabled: boolean;
  onApplyHeld: () => void;
  onResolve: () => void;
  onDetails: () => void;
}) {
  const n = p.notice;
  if (!n) return null;

  let alert: React.ReactNode;
  switch (n.kind) {
    case "stopped":
      alert =
        n.reason === "gone" ? (
          <Alert kind="warning" label="The configurator has stopped.">
            Nothing more can be changed here; close this tab.
          </Alert>
        ) : (
          <Alert kind="info" label="You quit the configurator.">
            Nothing more can be changed here; close this tab.
          </Alert>
        );
      break;
    case "saved":
      alert = (
        <Alert kind="success" label={n.title}>
          The configurator has closed; you can close this tab.
        </Alert>
      );
      break;
    case "conflict":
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
      break;
    case "skipped":
      alert = (
        <Alert kind="warning" label="Not applied:">
          <span title={n.reason}>
            {n.reason.replace(/\.$/, "")}. Nothing changed; the next edit tries again.
          </span>
        </Alert>
      );
      break;
    case "held":
      alert = (
        <Alert
          kind="warning"
          label={n.keys.length === 1 ? "1 change waits:" : `${n.keys.length} changes wait:`}
        >
          <span className="inline-flex flex-wrap items-center gap-2">
            <span>
              <code className="font-mono">{keyList(n.keys)}</code>. Applying{" "}
              {n.keys.length === 1 ? "it" : "them"} reopens the devices.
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
      break;
    case "applied":
      alert = (
        <Alert kind="success" label="Applied:">
          <code className="font-mono">{keyList(n.keys)}</code>, {n.effect} (revision {n.revision}).
        </Alert>
      );
      break;
  }
  return (
    <div className="border-t border-line-soft">
      <div className="mx-auto max-w-6xl px-4 py-2">{alert}</div>
    </div>
  );
}
