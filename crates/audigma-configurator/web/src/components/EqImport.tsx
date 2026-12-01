import { FileUp, Upload } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import type { EqImportResponse, EqPreset } from "../generated/types";
import type { Values } from "../lib/catalog";
import { api } from "../lib/client";
import {
  type EditQueue,
  importedPreset,
  importTarget,
  lineText,
  preampNote,
  presetNames,
  presetTable,
} from "../lib/eq";
import { control } from "./Form";
import { Btn } from "./Navbar";
import { Alert, Modal } from "./ui";

interface SourceError {
  message: string;
  lines: { line: number; message: string }[];
  file: string | null;
}

type Step =
  | { kind: "source"; text: string; error: SourceError | null }
  | {
      kind: "review";
      text: string;
      file: string | null;
      preset: EqPreset;
      name: string | null;
      result: EqImportResponse;
    };

export function ImportDialog(p: {
  set: Values;
  queue: EditQueue;
  select: (name: string) => void;
  onClose: () => void;
}) {
  const [step, setStep] = useState<Step>({ kind: "source", text: "", error: null });
  const [busy, setBusy] = useState(false);

  const read = async (text: string, file: string | null) => {
    setStep((s) => (s.kind === "source" ? { ...s, error: null } : s));
    setBusy(true);
    try {
      const result = await api.eqImport(file === null ? { text } : { text, file_name: file });
      if (result.preset !== null && result.errors.length === 0) {
        setStep({
          kind: "review",
          text: file === null ? text : step.text,
          file,
          preset: result.preset,
          name: result.name,
          result,
        });
      } else {
        setStep({
          kind: "source",
          text: file === null ? text : step.text,
          error: { message: "", lines: result.errors, file },
        });
      }
    } catch (e) {
      setStep({
        kind: "source",
        text: file === null ? text : step.text,
        error: { message: e instanceof Error ? e.message : String(e), lines: [], file },
      });
    } finally {
      setBusy(false);
    }
  };

  return (
    <Modal title="Import APO / AutoEQ filters" onClose={p.onClose}>
      {step.kind === "source" ? (
        <Source
          text={step.text}
          error={step.error}
          busy={busy}
          setText={(text) => setStep({ kind: "source", text, error: null })}
          read={read}
          onCancel={p.onClose}
        />
      ) : (
        <Review
          set={p.set}
          queue={p.queue}
          select={p.select}
          onClose={p.onClose}
          file={step.file}
          preset={step.preset}
          name={step.name}
          result={step.result}
          onBack={() => setStep({ kind: "source", text: step.text, error: null })}
        />
      )}
    </Modal>
  );
}

function Source(p: {
  text: string;
  error: SourceError | null;
  busy: boolean;
  setText: (text: string) => void;
  read: (text: string, file: string | null) => Promise<void>;
  onCancel: () => void;
}) {
  const [over, setOver] = useState(false);
  const input = useRef<HTMLInputElement>(null);

  const file = async (f: File | undefined) => {
    try {
      if (f) await p.read(await f.text(), f.name);
    } finally {
      if (input.current) input.current.value = "";
    }
  };

  return (
    <div className="space-y-3">
      <p className="text-muted">
        An Equalizer APO or AutoEQ ParametricEQ.txt, or a squig.link filters export.
      </p>
      {/* biome-ignore lint/a11y/noStaticElementInteractions: drop target; the file button is the keyboard path */}
      <div
        onDragOver={(e) => {
          e.preventDefault();
          setOver(true);
        }}
        onDragLeave={() => setOver(false)}
        onDrop={(e) => {
          e.preventDefault();
          setOver(false);
          if (!p.busy) void file(e.dataTransfer.files[0]);
        }}
        className={`flex h-24 flex-col items-center justify-center gap-1 rounded-ant border border-dashed text-center ${
          over ? "border-primary bg-primary-bg" : "border-line"
        }`}
      >
        <Upload size={18} aria-hidden className="text-muted" />
        <span className="text-muted">Drop a filter file here, or</span>
        <input
          ref={input}
          type="file"
          accept=".txt,text/plain"
          className="sr-only"
          aria-label="Upload a filter file"
          disabled={p.busy}
          onChange={(e) => void file(e.target.files?.[0])}
        />
        <Btn disabled={p.busy} onClick={() => input.current?.click()}>
          <FileUp size={14} aria-hidden /> Choose file…
        </Btn>
      </div>
      <div className="space-y-2">
        <textarea
          aria-label="Paste filter text"
          rows={6}
          placeholder="…or paste the filter text here"
          className="w-full rounded-ant border border-line bg-card p-2 font-mono disabled:opacity-50"
          value={p.text}
          disabled={p.busy}
          onChange={(e) => p.setText(e.target.value)}
        />
        <Btn
          primary
          disabled={p.busy || p.text.trim() === ""}
          onClick={() => void p.read(p.text, null)}
        >
          Read
        </Btn>
      </div>
      {p.error && (
        <Alert kind="error">
          {p.error.lines.length > 0 ? (
            <div>
              <p>Nothing was imported. Fix these lines:</p>
              {p.error.file !== null && <p className="font-mono">{p.error.file}</p>}
              <ul className="max-h-48 overflow-auto">
                {p.error.lines.map((e) => (
                  <li key={`${e.line}:${e.message}`}>{lineText(e)}</li>
                ))}
              </ul>
            </div>
          ) : (
            <span className="whitespace-pre-wrap">{p.error.message}</span>
          )}
        </Alert>
      )}
      <div className="text-right">
        <Btn onClick={p.onCancel}>Cancel</Btn>
      </div>
    </div>
  );
}

function Review(p: {
  set: Values;
  queue: EditQueue;
  select: (name: string) => void;
  onClose: () => void;
  onBack: () => void;
  file: string | null;
  preset: EqPreset;
  name: string | null;
  result: EqImportResponse;
}) {
  const [name, setName] = useState(p.name ?? "");
  const [description, setDescription] = useState(p.preset.description ?? "");
  const [busy, setBusy] = useState(false);
  const [refused, setRefused] = useState(false);
  const nameInput = useRef<HTMLInputElement>(null);
  useEffect(() => nameInput.current?.focus(), []);

  const filters = p.preset.filters ?? [];
  const count = filters.length;
  const partial = filters.some((f) => f.channels !== null && f.channels !== undefined);
  const preamp = preampNote(p.result.preamps);
  const { problem, replace } = importTarget(name, presetNames(p.set));
  const canConfirm = problem === null && !busy;

  const confirm = async () => {
    if (!canConfirm) return;
    setBusy(true);
    setRefused(false);
    const ok = await p.queue.run(() => ({
      set: { [`eq.presets.${name}`]: presetTable(importedPreset(p.preset, description)) },
      unset: [],
    }));
    if (ok) {
      p.select(name);
      p.onClose();
      return;
    }
    setBusy(false);
    setRefused(true);
  };

  const onKeyDown = (e: React.KeyboardEvent) => {
    if (e.key !== "Enter" || e.nativeEvent.isComposing) return;
    e.preventDefault();
    void confirm();
  };

  return (
    <div className="space-y-3">
      <p>
        <strong>
          {count} {count === 1 ? "filter" : "filters"}
        </strong>{" "}
        {p.file !== null ? (
          <>
            from <em>{p.file}</em>
          </>
        ) : (
          "from pasted text"
        )}
        {partial && " (some apply to one channel only)"}
      </p>
      {preamp !== null && (
        <p>
          Preamp in the file: {preamp}.
          <br />
          Dropped: audigma sets its own preamp so the EQ never clips.
        </p>
      )}
      {p.result.notes.length > 0 && (
        <ul className="max-h-48 overflow-auto text-muted">
          {p.result.notes.map((n) => (
            <li key={`${n.line}:${n.message}`}>{lineText(n)}</li>
          ))}
        </ul>
      )}
      {count === 0 && (
        <Alert kind="warning">The file has no active filters; the preset will be flat.</Alert>
      )}
      <label className="block space-y-1">
        <span className="font-semibold">Preset name</span>
        <input
          ref={nameInput}
          className={`${control} w-full`}
          value={name}
          disabled={busy}
          onChange={(e) => setName(e.target.value)}
          onKeyDown={onKeyDown}
        />
      </label>
      {problem !== null && <p className="text-danger">{problem}</p>}
      {replace && (
        <Alert kind="warning">
          A preset named “{name}” exists. Replacing it takes the new filters and description; slots
          that use it keep it.
        </Alert>
      )}
      <label className="block space-y-1">
        <span className="font-semibold">Description</span>
        <input
          className={`${control} w-full`}
          value={description}
          disabled={busy}
          onChange={(e) => setDescription(e.target.value)}
          onKeyDown={onKeyDown}
        />
      </label>
      {refused && <Alert kind="error">The draft refused the preset.</Alert>}
      <div className="flex justify-end gap-2">
        <Btn disabled={busy} onClick={p.onBack}>
          Back
        </Btn>
        <Btn onClick={p.onClose}>Cancel</Btn>
        <Btn
          primary={!replace}
          danger={replace}
          disabled={!canConfirm}
          onClick={() => void confirm()}
        >
          {replace ? "Replace" : "Import"}
        </Btn>
      </div>
    </div>
  );
}
