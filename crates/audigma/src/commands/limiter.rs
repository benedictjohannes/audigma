//! The safety-limiter and PCM-over figures shared by `status`, `convert` and `play`
//! (`docs/Telemetry.md`, `docs/processing/Limiter.md`): the report lines and JSON fields.

use audigma_dsp::config::TargetFormat;
use audigma_engine::{LimiterTelemetry, OfflineReport};
use serde_json::{Value, json};

/// The text of the limiter's figures: what the linked gain did, then the overs each channel
/// triggered.
pub fn limiter_line(l: &LimiterTelemetry) -> String {
    let overs: Vec<u64> = l.channels.iter().map(|c| c.overs).collect();
    format!(
        "{} engagements, {} frames limited, max reduction {:.2} dB (overs per channel: {})",
        l.engagements,
        l.engaged_frames,
        l.max_reduction_db,
        per_channel(&overs)
    )
}

/// Per-channel counts in channel order, `a / b`.
pub fn per_channel(counts: &[u64]) -> String {
    counts
        .iter()
        .map(u64::to_string)
        .collect::<Vec<_>>()
        .join(" / ")
}

/// The PCM over counts of an offline run; `None` for a DSD target.
fn pcm_overs(report: &OfflineReport) -> Option<&[u64]> {
    (report.target_format == TargetFormat::Pcm).then_some(&report.pcm_over_counts[..])
}

/// The summary lines of an offline run: the limiter (when on) and the PCM overs (PCM targets).
pub fn report_lines(report: &OfflineReport) -> Vec<String> {
    let limiter = report
        .limiter
        .map(|stats| format!("Limiter: {}", limiter_line(&LimiterTelemetry::of(&stats))));
    let overs = pcm_overs(report).map(|overs| format!("PCM Overs: {}", per_channel(overs)));
    limiter.into_iter().chain(overs).collect()
}

/// The `limiter` and `pcm_overs` fields of an offline run's JSON report, `null` when absent (the
/// limiter off, a DSD target), in the shape `status` uses.
pub fn report_json(report: &OfflineReport) -> (Value, Value) {
    let limiter = report
        .limiter
        .map_or(Value::Null, |stats| json!(LimiterTelemetry::of(&stats)));
    (limiter, json!(pcm_overs(report)))
}
