import { RefreshCw } from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
import type { ConvolutionResponse } from "../generated/types";
import { api } from "../lib/client";
import {
  convolutionCurves,
  convolutionGainText,
  convolutionLegend,
  convolutionRange,
  PREAMP_NOTE,
  peakMarker,
} from "../lib/convolution";
import { EqPlot, Legend, type PlotScales } from "./EqPlot";
import { Btn } from "./Navbar";
import { Alert } from "./ui";

/** Peak level, its frequency and the auto preamp level, drawn over the curves. */
function referenceLines(r: ConvolutionResponse, s: PlotScales) {
  const peak = peakMarker(r);
  const levels = [
    r.peak_gain_db !== null && { db: r.peak_gain_db, label: "peak", dash: "6 4" },
    r.preamp_db !== null && { db: r.preamp_db, label: "auto preamp", dash: "2 3" },
  ].filter((l) => l !== false);
  const sign = (db: number) => `${db > 0 ? "+" : db < 0 ? "\u2212" : ""}${Math.abs(db).toFixed(1)}`;
  return (
    <g>
      {levels.map((l) => (
        <g key={l.label}>
          <line
            x1={0}
            x2={s.width}
            y1={s.y(l.db)}
            y2={s.y(l.db)}
            className="stroke-muted"
            strokeDasharray={l.dash}
            strokeOpacity={0.8}
          />
          <text
            x={s.width - 4}
            y={s.y(l.db) - 4}
            textAnchor="end"
            className="fill-muted"
            fontSize={11}
          >
            {l.label} {sign(l.db)} dB
          </text>
        </g>
      ))}
      {peak && (
        <circle cx={s.x(peak.freqHz)} cy={s.y(peak.db)} r={4} className="fill-fg stroke-card" />
      )}
    </g>
  );
}

/**
 * The magnitude of a preset's impulse responses as the host reads them, with the source rate, the
 * auto preamp, the files or the loader's error. It loads on mount, when `name` changes and on
 * Refresh, not on every draft edit: a large IR takes a moment to read, and the host reads the
 * files of its saved configuration, not unsaved draft paths.
 */
export function ConvolutionPreview(p: { name: string }) {
  const { name } = p;
  const [result, setResult] = useState<ConvolutionResponse | null>(null);
  const [failure, setFailure] = useState<string | null>(null);
  const latest = useRef(0);
  const load = useCallback(() => {
    const id = ++latest.current;
    setResult(null);
    setFailure(null);
    api.convolutionResponse(name).then(
      (r) => id === latest.current && setResult(r),
      (e) => id === latest.current && setFailure(e instanceof Error ? e.message : String(e)),
    );
  }, [name]);
  useEffect(() => {
    load();
    return () => {
      latest.current++;
    };
  }, [load]);

  const gain = result ? convolutionGainText(result) : null;
  const curves = result ? convolutionCurves(result) : [];
  const showPlot = failure === null && result?.error == null;
  return (
    <div className="min-w-0 space-y-2">
      <div className="flex flex-wrap items-center gap-2">
        <Btn onClick={load}>
          <RefreshCw size={14} aria-hidden /> Refresh
        </Btn>
        <span className="text-sm text-muted">
          Reads the files of <code>{name}</code> as the host has them saved, not unsaved draft
          paths.
        </span>
      </div>
      {failure !== null && <Alert kind="error">{failure}</Alert>}
      {result?.error != null && (
        <Alert kind="error">
          <span className="whitespace-pre-wrap">{result.error}</span>
        </Alert>
      )}
      {showPlot && (
        <>
          <EqPlot
            freqs={result?.freqs_hz ?? []}
            curves={curves}
            height={220}
            range={result ? convolutionRange(result, curves) : undefined}
            message={result === null ? "Loading…" : undefined}
            ariaLabel={`Magnitude response of the impulse responses of ${name}`}
            svgOverlay={result ? (s) => referenceLines(result, s) : undefined}
          />
          <Legend entries={convolutionLegend(curves)} />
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
    </div>
  );
}
