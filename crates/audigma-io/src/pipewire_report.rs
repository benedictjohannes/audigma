//! Data types of the PipeWire registry probe, kept free of the `pipewire` crate so frontends can
//! carry the report in builds without PipeWire.

use serde::{Deserialize, Serialize};

/// One `Audio/Sink` node found in the registry.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PipeWireSinkInfo {
    /// Registry object id (changes between sessions; not usable in configuration).
    pub id: u32,
    /// `node.name`, the value for `output.target_node`.
    pub node_name: String,
    /// `node.description`, or `node.nick` when no description is set.
    pub description: Option<String>,
    /// `device.api` of the backing device (e.g. `alsa`), when the node has one.
    pub device_api: Option<String>,
    /// ALSA card index (`alsa.card`); matches `AlsaCardReport::index` from the ALSA probe.
    pub alsa_card: Option<u32>,
    /// ALSA card name (`alsa.card_name`).
    pub alsa_card_name: Option<String>,
    /// ALSA path of the node (`api.alsa.path`, e.g. `hw:Generic,9`).
    pub alsa_path: Option<String>,
}

/// Result of a PipeWire registry probe.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PipeWireProbeReport {
    /// Sinks other than audigma's own virtual sinks, ordered by `node.name`.
    pub sinks: Vec<PipeWireSinkInfo>,
}
