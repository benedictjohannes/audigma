//! The daemon's convolution state: what the active `[convolution]` preset asks for
//! ([`Wanted`]), the filters prepared for it ([`Prepared`]) and the decision, per apply, whether
//! to keep them, rebuild them or drop them ([`resolve`]).
//!
//! # Why the bank is part of the effective state
//! The loop thread builds a pipeline from the effective settings at every rebuild and rate
//! switch, and must never read a file or compile a filter. So the files are loaded and the bank
//! compiled for every reachable rate here, on the apply thread (at startup, before streaming),
//! and `DaemonConfig` keeps the result next to the effective settings: a pipeline reads both
//! under one lock and only picks the entry of its rate.
//!
//! # What forces a rebuild
//! The settings diff covers every key. Two facts are not keys: an IR file overwritten in place
//! (found by re-hashing on a file apply, `ApplySource::File`, because a pin or no pin makes no
//! difference to that), and the set of rates the bank must hold (a function of `[input]` and
//! `[target]`, not an input of its own). They become [`RebuildReason`]s the report carries. They
//! only matter when the diff itself stays below a rebuild: an apply that changes `[convolution]`,
//! `input.allowed_rates` and the like already rebuilds.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use audigma_configurator::live::RebuildReason;
use audigma_engine::{ConvolutionBank, PipelineTopology};
use audigma_settings::{ConvolutionPreset, LoadedIr, Settings};

use crate::commands::convolution::{config_dir, load_preset, prepare_bank};

/// Everything the prepared filters depend on, resolved from the effective settings: the active
/// preset's content, the base directory its paths resolve against, the channel positions and the
/// rates the bank holds. Comparable, like the EQ's source.
#[derive(Debug, Clone, PartialEq)]
pub struct Wanted {
    pub name: String,
    pub preset: ConvolutionPreset,
    pub base_dir: PathBuf,
    pub positions: Vec<String>,
    pub rates: Vec<u32>,
}

impl Wanted {
    /// The request of `settings`, `None` when convolution is off (not selected, disabled). The
    /// bank holds every reachable rate and the `also` rates (the one a stream runs at now).
    pub fn of(settings: &Settings, base_dir: &Path, also: &[u32]) -> Option<Self> {
        let (name, preset) = settings.convolution_config().active()?;
        Some(Self {
            name: name.to_string(),
            preset: preset.clone(),
            base_dir: base_dir.to_path_buf(),
            positions: settings
                .input
                .clone()
                .unwrap_or_default()
                .resolved_channel_positions(),
            rates: {
                let mut rates = PipelineTopology::reachable_intermediate_rates(settings);
                rates.extend_from_slice(also);
                rates.sort_unstable();
                rates.dedup();
                rates
            },
        })
    }

    fn load(&self) -> Result<LoadedIr, String> {
        load_preset(
            &self.name,
            &self.preset,
            &self.positions,
            Some(&self.base_dir),
        )
        .map_err(|e| match e {
            crate::error::CliError::Config(message) => message,
            other => other.to_string(),
        })
    }
}

/// The filters prepared for a [`Wanted`]. Immutable; shared by `Arc`.
pub struct Prepared {
    pub wanted: Wanted,
    pub content_hash: [u8; 32],
    pub source_rate_hz: u32,
    pub files: Vec<PathBuf>,
    pub bank: Arc<ConvolutionBank>,
}

/// What an apply changed about the prepared filters, for the `convolution_apply` log.
pub enum Event {
    /// Filters were compiled, or (`reused`) the compiled bank kept under a new preset label.
    Prepared {
        prepared: Arc<Prepared>,
        prepare_ms: u128,
        reused: bool,
    },
    /// Convolution was switched off and the bank dropped.
    Off,
}

/// The decision of one apply.
pub struct Outcome {
    /// The filters the daemon holds afterwards (`None`: off).
    pub next: Option<Arc<Prepared>>,
    /// Facts that force a rebuild beyond the changed keys.
    pub reasons: Vec<RebuildReason>,
    /// What to log once the apply is committed.
    pub event: Option<Event>,
}

/// Decides what the daemon holds after an apply that wants `wanted`, given the `current` filters.
///
/// - Off: nothing is held, no I/O.
/// - `wanted` equals the current request and `reload` is not set: the filters stay, no I/O.
/// - Otherwise the files are loaded (verifying pins). If the content, channel positions and rates
///   equal the current ones the compiled bank is kept (a description edit, a rename); else it is
///   compiled for every rate, or, with `compile` false (a dry run), left alone after the files
///   were read and checked.
///
/// # Errors
/// The loader's or the compiler's message; nothing was changed.
pub fn resolve(
    current: Option<&Arc<Prepared>>,
    wanted: Option<Wanted>,
    reload: bool,
    compile: bool,
) -> Result<Outcome, String> {
    let keep = |event| Outcome {
        next: current.cloned(),
        reasons: Vec::new(),
        event,
    };
    let Some(wanted) = wanted else {
        return Ok(Outcome {
            next: None,
            reasons: Vec::new(),
            event: current.map(|_| Event::Off),
        });
    };
    if let Some(c) = current
        && c.wanted == wanted
        && !reload
    {
        return Ok(keep(None));
    }

    let loaded = wanted.load()?;
    let mut reasons = Vec::new();
    if let Some(c) = current {
        if c.wanted.name == wanted.name && c.content_hash != loaded.content_hash {
            reasons.push(RebuildReason::ConvolutionFilesChanged {
                preset: wanted.name.clone(),
            });
        }
        if c.wanted.rates != wanted.rates {
            reasons.push(RebuildReason::ConvolutionRatesChanged);
        }
    }

    let same_filters = current.filter(|c| {
        c.content_hash == loaded.content_hash
            && c.wanted.positions == wanted.positions
            && c.wanted.rates == wanted.rates
    });
    if !compile {
        return Ok(Outcome {
            next: current.cloned(),
            reasons,
            event: None,
        });
    }
    let start = Instant::now();
    let (bank, reused) = match same_filters {
        Some(c) => (Arc::clone(&c.bank), true),
        None => (
            Arc::new(prepare_bank(&loaded, &wanted.rates).map_err(|e| e.to_string())?),
            false,
        ),
    };
    let unchanged = current.is_some_and(|c| c.wanted == wanted) && reused;
    let prepared = Arc::new(Prepared {
        wanted,
        content_hash: loaded.content_hash,
        source_rate_hz: loaded.source_rate_hz,
        files: loaded.files,
        bank,
    });
    Ok(Outcome {
        next: Some(Arc::clone(&prepared)),
        reasons,
        event: (!unchanged).then(|| Event::Prepared {
            prepared,
            prepare_ms: start.elapsed().as_millis(),
            reused,
        }),
    })
}

/// Loads and prepares the convolution of the settings a daemon starts with (`None`: off).
///
/// # Errors
/// The loader's or the compiler's message: the daemon does not start, as for an invalid config.
pub fn startup(settings: &Settings, config_file: &Path) -> Result<Option<Arc<Prepared>>, String> {
    let wanted = Wanted::of(settings, &config_dir(config_file), &[]);
    let outcome = resolve(None, wanted, true, true)?;
    if let Some(event) = &outcome.event {
        log(event);
    }
    Ok(outcome.next)
}

/// Logs the `convolution_apply` event.
pub fn log(event: &Event) {
    match event {
        Event::Off => tracing::info!(
            target: "audigma::daemon",
            event = audigma_log::CONVOLUTION_APPLY,
            preset = "off",
            "convolution off"
        ),
        Event::Prepared {
            prepared,
            prepare_ms,
            reused,
        } => {
            let bank = &prepared.bank;
            let preamps: Vec<f64> = bank
                .rates()
                .filter_map(|r| bank.get(r))
                .map(|c| c.preamp_db)
                .collect();
            let (min, max) = preamps
                .iter()
                .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), &p| {
                    (lo.min(p), hi.max(p))
                });
            let preamp_db = if preamps.is_empty() {
                String::new()
            } else if (max - min).abs() < 0.005 {
                format!("{min:.2}")
            } else {
                format!("{min:.2}..{max:.2}")
            };
            tracing::info!(
                target: "audigma::daemon",
                event = audigma_log::CONVOLUTION_APPLY,
                preset = %prepared.wanted.name,
                files = %prepared
                    .files
                    .iter()
                    .map(|f| f.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", "),
                source_rate_hz = prepared.source_rate_hz,
                channels = bank.channels().unwrap_or(0),
                rates = %bank
                    .rates()
                    .map(|r| r.to_string())
                    .collect::<Vec<_>>()
                    .join(", "),
                preamp_db = %preamp_db,
                prepare_ms = *prepare_ms as u64,
                reused = *reused,
                "convolution prepared"
            );
        }
    }
}
