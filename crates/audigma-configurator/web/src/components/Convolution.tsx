import { FileUp, RefreshCw } from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
import type { ConvolutionResponse } from "../generated/types";
import { ApiFailure, api } from "../lib/client";
import {
  convolutionCurves,
  convolutionGainText,
  convolutionPresetNames,
  existsText,
  fileToBase64,
  type ImportPick,
  importRequest,
  PREAMP_NOTE,
  pickConvolution,
  selectedConvolution,
  suggestPresetName,
} from "../lib/convolution";
import { usePageArg } from "../lib/route";
import { EqPlot, Legend } from "./EqPlot";
import { control, type FormProps } from "./Form";
import { Btn } from "./Navbar";
import { Alert, Modal, Tag } from "./ui";

export type ConvolutionPageProps = Pick<FormProps, "set" | "locked" | "refresh"> & {
  /** Back to the form. */
  onBack: () => void;
};

/**
 * The convolution panel: pick a preset of the draft, see the magnitude of its impulse responses,
 * the files, the source rate and the auto preamp, or the loader's error. Loading happens on
 * explicit actions (open, preset change, Refresh, import), not on every edit, because a large IR
 * takes a moment to read.
 */
export function ConvolutionPage(p: ConvolutionPageProps) {
  const [chosen, setChosen] = usePageArg("convolution");
  const names = convolutionPresetNames(p.set);
  const selected = pickConvolution(p.set, chosen);
  // The URL always names the effective selection.
  // biome-ignore lint/correctness/useExhaustiveDependencies: `setChosen` is stable per page
  useEffect(() => {
    if (selected !== null && selected !== chosen) setChosen(selected);
  }, [selected, chosen]);
  const [result, setResult] = useState<ConvolutionResponse | null>(null);
  const [failure, setFailure] = useState<string | null>(null);
  const [importing, setImporting] = useState(false);
  const latest = useRef(0);
  const load = useCallback((name: string | null) => {
    const id = ++latest.current;
    setResult(null);
    setFailure(null);
    if (name === null) return;
    api.convolutionResponse(name).then(
      (r) => id === latest.current && setResult(r),
      (e) => id === latest.current && setFailure(e instanceof Error ? e.message : String(e)),
    );
  }, []);
  // biome-ignore lint/correctness/useExhaustiveDependencies: reload on a preset change only
  useEffect(() => load(selected), [selected]);

  const active = selectedConvolution(p.set);
  const gain = result ? convolutionGainText(result) : null;
  const curves = result ? convolutionCurves(result) : [];
  return (
    <fieldset disabled={p.locked !== null} className="min-w-0 space-y-3">
      <div className="flex items-center gap-2 px-1">
        <h2 className="mr-auto text-base font-semibold">Convolution</h2>
        <Btn onClick={p.onBack}>Back to the form</Btn>
      </div>
      {p.locked && <Alert kind="info">{p.locked}</Alert>}
      <section className="space-y-2 rounded-ant border border-line-soft bg-card p-3">
        <div className="flex flex-wrap items-center gap-2">
          <label htmlFor="conv-preset" className="text-sm font-semibold">
            Preset
          </label>
          <select
            id="conv-preset"
            className={control}
            value={selected ?? ""}
            disabled={names.length === 0}
            onChange={(e) => setChosen(e.target.value)}
          >
            {names.length === 0 && <option value="">No presets yet</option>}
            {names.map((n) => (
              <option key={n} value={n}>
                {n}
              </option>
            ))}
          </select>
          {selected !== null && selected === active && <Tag tone="primary">selected</Tag>}
          <Btn disabled={selected === null} onClick={() => load(selected)}>
            <RefreshCw size={14} aria-hidden /> Refresh
          </Btn>
          <span className="mr-auto" />
          <Btn onClick={() => setImporting(true)}>
            <FileUp size={14} aria-hidden /> Import IR…
          </Btn>
        </div>
        {failure !== null && <Alert kind="error">{failure}</Alert>}
        {result?.error != null && (
          <Alert kind="error">
            <span className="whitespace-pre-wrap">{result.error}</span>
          </Alert>
        )}
        {selected !== null && failure === null && result?.error == null && (
          <>
            <EqPlot
              freqs={result?.freqs_hz ?? []}
              curves={curves}
              height={220}
              message={result === null ? "Loading…" : undefined}
              ariaLabel={`Magnitude response of the impulse responses of ${selected}`}
            />
            <Legend
              entries={curves.map((c) => ({
                key: c.key,
                label: c.position ?? "",
                color: c.color,
                style: c.style,
              }))}
            />
          </>
        )}
        {result && result.error == null && (
          <dl className="space-y-1 text-sm">
            {result.source_rate_hz !== null && (
              <div>
                <dt className="inline text-muted">Source rate: </dt>
                <dd className="inline">{result.source_rate_hz} Hz</dd>
              </div>
            )}
            {gain && (
              <div>
                <dt className="inline text-muted">Gain: </dt>
                <dd className="inline" title={PREAMP_NOTE}>
                  {gain}
                </dd>
                <p className="text-muted">{PREAMP_NOTE}</p>
              </div>
            )}
            <div>
              <dt className="text-muted">Files</dt>
              <dd>
                <ul className="font-mono">
                  {result.files.map((f) => (
                    <li key={f} className="break-all">
                      {f}
                    </li>
                  ))}
                </ul>
              </dd>
            </div>
          </dl>
        )}
        {selected === null && (
          <p className="text-sm text-muted">
            No presets yet. Import an impulse response, or add one in the form.
          </p>
        )}
        <p className="text-sm text-muted">
          Which preset runs, and whether convolution is on, are set in the form.
        </p>
      </section>
      {importing && (
        <ImportDialog
          existing={names}
          onClose={() => setImporting(false)}
          onDone={(name) => {
            setImporting(false);
            p.refresh();
            if (name === selected) load(name);
            else setChosen(name);
          }}
        />
      )}
    </fieldset>
  );
}

function ImportDialog(p: {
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
