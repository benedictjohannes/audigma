//! The editor side of live configuration: a [`LiveLink`] over the control socket.

use audigma_configurator::live::{ApplyReport, ConfigDocument, ConfigError, LiveLink, SaveOutcome};

use super::{ControlClient, Instance, IpcRequest, IpcResponse};
use crate::live_config::{ApplySource, build_id};

/// Talks to the daemon of one instance. A daemon of another build is refused already at
/// [`LiveLink::get`], so an editor never works on a document it could not apply.
pub struct IpcLink {
    instance: Instance,
}

impl IpcLink {
    pub fn new(instance: Instance) -> Self {
        Self { instance }
    }

    fn call(&self, request: IpcRequest) -> Result<IpcResponse, ConfigError> {
        match ControlClient::send(&self.instance, request) {
            Ok(IpcResponse::ConfigError(e)) => Err(e),
            Ok(IpcResponse::Error(message)) => Err(ConfigError::Failed(message)),
            Ok(response) => Ok(response),
            Err(e) => Err(ConfigError::Unreachable(e.to_string())),
        }
    }
}

fn unexpected(response: IpcResponse) -> ConfigError {
    ConfigError::Failed(format!("unexpected answer from the daemon: {response:?}"))
}

impl LiveLink for IpcLink {
    fn get(&self) -> Result<ConfigDocument, ConfigError> {
        match self.call(IpcRequest::ConfigGet)? {
            IpcResponse::ConfigDocument(doc) if doc.build_id == build_id() => Ok(*doc),
            IpcResponse::ConfigDocument(_) => Err(ConfigError::BuildMismatch),
            other => Err(unexpected(other)),
        }
    }

    fn apply(
        &self,
        toml: String,
        base_revision: u64,
        dry_run: bool,
    ) -> Result<ApplyReport, ConfigError> {
        let source = ApplySource::Document {
            toml,
            base_revision,
            build_id: build_id().to_string(),
        };
        match self.call(IpcRequest::ConfigApply { source, dry_run })? {
            IpcResponse::ConfigApplied(report) => Ok(*report),
            other => Err(unexpected(other)),
        }
    }

    fn save(&self, base_revision: u64) -> Result<SaveOutcome, ConfigError> {
        let request = IpcRequest::ConfigSave {
            base_revision: Some(base_revision),
            build_id: Some(build_id().to_string()),
            force: false,
        };
        match self.call(request)? {
            IpcResponse::ConfigSaved(outcome) => Ok(outcome),
            other => Err(unexpected(other)),
        }
    }
}
