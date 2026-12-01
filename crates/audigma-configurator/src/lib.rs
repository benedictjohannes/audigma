//! `audigma-configurator`: the core behind `audigma configure`.
//!
//! Today this crate holds the schema pipeline ([`schema`]) and the assists ([`assist`]: probes,
//! capability check, benchmark), the [`draft`] being edited and the config [`writer`]. It
//! re-exports the metadata types so frontends
//! depend on one crate.

pub mod apo;
pub mod assist;
pub mod draft;
pub mod guided;
pub mod live;
pub mod schema;
#[cfg(feature = "tui")]
pub mod tui;
pub mod web;
pub mod writer;

pub use audigma_settings::meta;
