import { FileUp } from "lucide-react";
import { useState } from "react";
import { ApiFailure, api } from "../lib/client";
import {
  existsText,
  fileToBase64,
  type ImportPick,
  importRequest,
  suggestPresetName,
} from "../lib/convolution";
import { Btn } from "./Navbar";
import { Alert, control, Modal, Tag } from "./ui";

/** Picks IR files, names the preset and sends the import; the host copies the files next to the config. */
export function ImportDialog(p: {
  existing: string[];
  onClose: () => void;
  onDone: (name: string) => void;
}) {
  const [picks, setPicks] = useState<ImportPick[]>([]);
  const [name, setName] = useState("");
  const [description, setDescription] = useState("");
  const [overwrite, setOverwrite] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [exists, setExists] = useState<string | null>(null);

  const choose = async (files: FileList | null) => {
    if (files === null || files.length === 0) return;
    setError(null);
    setExists(null);
    try {
      const read = await Promise.all(
        [...files].map(async (f) => ({
          fileName: f.name,
          data: await fileToBase64(f),
          position: "",
        })),
      );
      setPicks(read);
      if (name === "") setName(suggestPresetName(read[0]?.fileName ?? ""));
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  };

  const send = async () => {
    setBusy(true);
    setError(null);
    try {
      const done = await api.convolutionImport(importRequest(name, description, overwrite, picks));
      p.onDone(done.name);
    } catch (e) {
      const text = e instanceof ApiFailure && e.status === 409 ? existsText(e.body) : null;
      if (text !== null) {
        setExists(text);
        setOverwrite(false);
      } else setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const multi = picks.length > 1;
  const ready =
    picks.length > 0 && name !== "" && (!multi || picks.every((x) => x.position.trim() !== ""));
  return (
    <Modal title="Import impulse response" onClose={p.onClose}>
      <div className="space-y-3">
        <p className="text-sm text-muted">
          WAV or FLAC. Files are checked, then copied to <code>ir/</code> next to the config file,
          and the preset is added to the draft with relative paths and SHA-256 pins. One file serves
          every channel (or has one channel per input channel); several files each need a channel
          position.
        </p>
        <input
          type="file"
          multiple
          accept=".wav,.flac,audio/wav,audio/flac"
          aria-label="Choose impulse response files"
          disabled={busy}
          onChange={(e) => void choose(e.target.files)}
        />
        {multi && (
          <ul className="space-y-1">
            {picks.map((x, i) => (
              <li key={x.fileName} className="flex items-center gap-2">
                <span className="min-w-0 flex-1 truncate font-mono">{x.fileName}</span>
                <input
                  className={`${control} w-24`}
                  placeholder="FL"
                  aria-label={`Channel position of ${x.fileName}`}
                  value={x.position}
                  onChange={(e) =>
                    setPicks(
                      picks.map((y, j) => (j === i ? { ...y, position: e.target.value } : y)),
                    )
                  }
                />
              </li>
            ))}
          </ul>
        )}
        <div className="flex flex-wrap items-center gap-2">
          <label htmlFor="conv-name" className="text-sm font-semibold">
            Preset name
          </label>
          <input
            id="conv-name"
            className={control}
            maxLength={32}
            value={name}
            onChange={(e) => {
              setName(e.target.value);
              setExists(null);
            }}
          />
          {p.existing.includes(name) && <Tag tone="warning">exists</Tag>}
        </div>
        <div className="flex flex-wrap items-center gap-2">
          <label htmlFor="conv-desc" className="text-sm font-semibold">
            Description
          </label>
          <input
            id="conv-desc"
            className={`${control} min-w-0 flex-1`}
            placeholder="defaults to the file name"
            value={description}
            onChange={(e) => setDescription(e.target.value)}
          />
        </div>
        {exists !== null && (
          <Alert kind="warning">
            {exists}{" "}
            <label className="inline-flex items-center gap-1">
              <input
                type="checkbox"
                checked={overwrite}
                onChange={(e) => setOverwrite(e.target.checked)}
              />
              Overwrite
            </label>
          </Alert>
        )}
        {error !== null && (
          <Alert kind="error">
            <span className="whitespace-pre-wrap">{error}</span>
          </Alert>
        )}
        <div className="flex justify-end gap-2">
          <Btn onClick={p.onClose}>Cancel</Btn>
          <Btn
            primary
            disabled={busy || !ready || (exists !== null && !overwrite)}
            onClick={() => void send()}
          >
            Import
          </Btn>
        </div>
      </div>
    </Modal>
  );
}

/** `Import IR…`: opens the dialog, and re-reads the draft once the host has added the preset. */
export function ImportButton(p: { existing: string[]; refresh: () => void }) {
  const [open, setOpen] = useState(false);
  return (
    <>
      <Btn onClick={() => setOpen(true)}>
        <FileUp size={14} aria-hidden /> Import IR…
      </Btn>
      {open && (
        <ImportDialog
          existing={p.existing}
          onClose={() => setOpen(false)}
          onDone={() => {
            setOpen(false);
            p.refresh();
          }}
        />
      )}
    </>
  );
}
