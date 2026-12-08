//! Latency reporting into the PipeWire graph (`docs/backends/PipeWire.md §5`).
//!
//! A `pw_stream` only reaches its peers through its port's `SPA_PARAM_Latency`: a
//! `SPA_PARAM_ProcessLatency` set on a stream is handed back to the application and added to no
//! port. So each stream publishes the end-to-end figure as a `Latency` param in its own direction
//! (the only one a stream may set), as PipeWire's loopback module does: the sink, an input
//! stream, its playback latency; the output stream its capture latency. `ProcessLatency` is set on
//! the sink as well, carrying only the DSP part, so tools can read that part on its own.
//!
//! The streams read the opposite direction from their peers (the output stream the device's
//! playback latency, the sink its sources' capture latency). Part of that is in quanta and samples
//! of the graph it came from, which is not the other stream's graph (the sink drives its own), so it
//! is kept as received and converted to time with the quantum and rate current when it is read.

use super::PipeWireError;
use audigma_engine::NsRange;
use libspa::pod::deserialize::PodDeserializer;
use libspa::pod::serialize::PodSerializer;
use libspa::pod::{Object, Pod, Property, Value};
use libspa::sys as spa;
use libspa::utils::{Direction, Id, SpaTypes};
use std::sync::Mutex;

/// A `SPA_PARAM_Latency` as received: `quantum` in graph cycles, `rate` in samples at the graph
/// rate, `ns` in nanoseconds, each a min/max pair (`struct spa_latency_info`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(super) struct GraphLatency {
    pub min_quantum: f32,
    pub max_quantum: f32,
    pub min_rate: i32,
    pub max_rate: i32,
    pub min_ns: i64,
    pub max_ns: i64,
}

impl GraphLatency {
    /// The latency in time, with the graph cycle `quantum_frames` long at `rate_hz`. Without a
    /// known rate only the `ns` part is counted.
    pub fn to_ns(self, quantum_frames: u32, rate_hz: u32) -> NsRange {
        let at = |quantum: f32, samples: i32, ns: i64| -> u64 {
            let mut total = ns.max(0) as f64;
            if rate_hz > 0 {
                let frames = f64::from(quantum.max(0.0)) * f64::from(quantum_frames)
                    + f64::from(samples.max(0));
                total += frames * 1e9 / f64::from(rate_hz);
            }
            total.round() as u64
        };
        NsRange {
            min: at(self.min_quantum, self.min_rate, self.min_ns),
            max: at(self.max_quantum, self.max_rate, self.max_ns),
        }
    }
}

/// What a stream publishes: a `Latency` param in its own direction and, on the sink, a
/// `ProcessLatency` with the DSP part.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Publication {
    pub latency: NsRange,
    pub process_ns: Option<u64>,
}

/// The latency state a stream shares with its owner: the publication waiting for the PipeWire
/// thread, and the opposite-direction latency the stream received.
#[derive(Default)]
pub(super) struct LatencySlot {
    pending: Mutex<Option<Publication>>,
    received: Mutex<Option<GraphLatency>>,
}

impl LatencySlot {
    /// Queues `publication` for the PipeWire thread ([`Self::apply`]); a newer one replaces it.
    pub fn publish(&self, publication: Publication) {
        *self.pending.lock().unwrap() = Some(publication);
    }

    /// The opposite-direction latency received from the peers, if any.
    pub fn received(&self) -> Option<GraphLatency> {
        *self.received.lock().unwrap()
    }

    /// Records a `Latency` param from `param_changed` when it is in `wanted` direction (a stream
    /// also sees its own); `None` (the param was cleared) forgets the previous one.
    pub fn receive(&self, param: Option<&Pod>, wanted: Direction) {
        let parsed = match param {
            Some(pod) => match parse_latency_pod(pod.as_bytes()) {
                Some((direction, latency)) if direction == wanted => Some(latency),
                _ => return,
            },
            None => None,
        };
        *self.received.lock().unwrap() = parsed;
    }

    /// Writes a queued publication to `stream` as `direction` params. Runs on the stream's
    /// PipeWire thread; a write the stream refuses stays queued for the next pass.
    pub fn apply(&self, stream: &pipewire::stream::Stream, direction: Direction) {
        let Some(publication) = self.pending.lock().unwrap().take() else {
            return;
        };
        let latency = build_latency_pod(direction, publication.latency);
        let process = publication.process_ns.map(build_process_latency_pod);
        let written = match (&latency, &process) {
            (Ok(latency), None) => update_params(stream, &[latency]),
            (Ok(latency), Some(Ok(process))) => update_params(stream, &[latency, process]),
            _ => {
                // A POD that does not serialize never will; drop it rather than retry forever.
                tracing::warn!(
                    target: "audigma::pipewire",
                    "latency params could not be built; not published"
                );
                return;
            }
        };
        if written {
            tracing::debug!(
                target: "audigma::pipewire",
                event = "latency_published",
                direction = ?direction,
                min_ns = publication.latency.min,
                max_ns = publication.latency.max,
                process_ns = publication.process_ns,
                "latency published to the graph"
            );
        } else {
            self.pending.lock().unwrap().get_or_insert(publication);
        }
    }
}

fn update_params(stream: &pipewire::stream::Stream, pods: &[&Vec<u8>]) -> bool {
    let mut params: Vec<&Pod> = pods.iter().filter_map(|b| Pod::from_bytes(b)).collect();
    params.len() == pods.len() && stream.update_params(&mut params).is_ok()
}

fn serialize(
    type_: SpaTypes,
    id: libspa::param::ParamType,
    properties: Vec<Property>,
) -> Result<Vec<u8>, PipeWireError> {
    PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &Value::Object(Object {
            type_: type_.as_raw(),
            id: id.as_raw(),
            properties,
        }),
    )
    .map(|(cursor, _)| cursor.into_inner())
    .map_err(|e| PipeWireError::FormatPod(format!("{e:?}")))
}

fn ns_i64(ns: u64) -> i64 {
    i64::try_from(ns).unwrap_or(i64::MAX)
}

/// A `SPA_PARAM_Latency` of `range` in `direction`, in nanoseconds only (`spa_latency_build`).
pub(super) fn build_latency_pod(
    direction: Direction,
    range: NsRange,
) -> Result<Vec<u8>, PipeWireError> {
    serialize(
        SpaTypes::ObjectParamLatency,
        libspa::param::ParamType::Latency,
        vec![
            Property::new(
                spa::SPA_PARAM_LATENCY_direction,
                Value::Id(Id(direction.as_raw())),
            ),
            Property::new(spa::SPA_PARAM_LATENCY_minQuantum, Value::Float(0.0)),
            Property::new(spa::SPA_PARAM_LATENCY_maxQuantum, Value::Float(0.0)),
            Property::new(spa::SPA_PARAM_LATENCY_minRate, Value::Int(0)),
            Property::new(spa::SPA_PARAM_LATENCY_maxRate, Value::Int(0)),
            Property::new(spa::SPA_PARAM_LATENCY_minNs, Value::Long(ns_i64(range.min))),
            Property::new(spa::SPA_PARAM_LATENCY_maxNs, Value::Long(ns_i64(range.max))),
        ],
    )
}

/// A `SPA_PARAM_ProcessLatency` of `ns` (`spa_process_latency_build`).
pub(super) fn build_process_latency_pod(ns: u64) -> Result<Vec<u8>, PipeWireError> {
    serialize(
        SpaTypes::ObjectParamProcessLatency,
        libspa::param::ParamType::ProcessLatency,
        vec![
            Property::new(spa::SPA_PARAM_PROCESS_LATENCY_quantum, Value::Float(0.0)),
            Property::new(spa::SPA_PARAM_PROCESS_LATENCY_rate, Value::Int(0)),
            Property::new(spa::SPA_PARAM_PROCESS_LATENCY_ns, Value::Long(ns_i64(ns))),
        ],
    )
}

/// The direction and values of a `SPA_PARAM_Latency` POD (`spa_latency_parse`: every value but
/// the direction is optional and defaults to zero).
pub(super) fn parse_latency_pod(bytes: &[u8]) -> Option<(Direction, GraphLatency)> {
    let Ok((_, Value::Object(obj))) = PodDeserializer::deserialize_any_from(bytes) else {
        return None;
    };
    if obj.type_ != SpaTypes::ObjectParamLatency.as_raw() {
        return None;
    }
    let mut direction = None;
    let mut info = GraphLatency::default();
    for prop in obj.properties {
        match (prop.key, prop.value) {
            (spa::SPA_PARAM_LATENCY_direction, Value::Id(Id(d))) => {
                // `spa_latency_parse` keeps the low bit only.
                direction = Some(if d & 1 == 0 {
                    Direction::Input
                } else {
                    Direction::Output
                });
            }
            (spa::SPA_PARAM_LATENCY_minQuantum, Value::Float(v)) => info.min_quantum = v,
            (spa::SPA_PARAM_LATENCY_maxQuantum, Value::Float(v)) => info.max_quantum = v,
            (spa::SPA_PARAM_LATENCY_minRate, Value::Int(v)) => info.min_rate = v,
            (spa::SPA_PARAM_LATENCY_maxRate, Value::Int(v)) => info.max_rate = v,
            (spa::SPA_PARAM_LATENCY_minNs, Value::Long(v)) => info.min_ns = v,
            (spa::SPA_PARAM_LATENCY_maxNs, Value::Long(v)) => info.max_ns = v,
            _ => {}
        }
    }
    Some((direction?, info))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latency_pod_round_trips_direction_and_nanoseconds() {
        for direction in [Direction::Input, Direction::Output] {
            let range = NsRange {
                min: 212_000_000,
                max: 235_000_000,
            };
            let bytes = build_latency_pod(direction, range).unwrap();
            let (parsed_direction, info) = parse_latency_pod(&bytes).unwrap();
            assert_eq!(parsed_direction, direction);
            assert_eq!(info.to_ns(1024, 48_000), range);
        }
    }

    #[test]
    fn process_latency_pod_is_not_a_latency_pod() {
        let bytes = build_process_latency_pod(5_000_000).unwrap();
        assert!(parse_latency_pod(&bytes).is_none());
    }

    #[test]
    fn received_latency_converts_quanta_and_samples_with_the_graph_it_came_from() {
        // An ALSA sink's usual report: 1 quantum plus a fixed headroom in samples.
        let info = GraphLatency {
            min_quantum: 1.0,
            max_quantum: 1.0,
            min_rate: 256,
            max_rate: 512,
            min_ns: 1_000,
            max_ns: 2_000,
        };
        // 1024 + 256 frames at 48 kHz = 26.666… ms.
        assert_eq!(
            info.to_ns(1024, 48_000),
            NsRange {
                min: 26_666_667 + 1_000,
                max: 32_000_000 + 2_000,
            }
        );
        // At twice the rate and quantum the cycle lasts as long, the samples half as long.
        assert_eq!(info.to_ns(2048, 96_000).min, 24_000_000 + 1_000);
        // No rate yet: only the time part counts.
        assert_eq!(
            info.to_ns(1024, 0),
            NsRange {
                min: 1_000,
                max: 2_000
            }
        );
    }
}
