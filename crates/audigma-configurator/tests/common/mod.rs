//! A fake daemon shared by the live-editing tests of the web and terminal configurators.
#![allow(dead_code)]

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use audigma_configurator::live::{
    ApplyReport, ConfigDocument, ConfigError, FileComparison, LiveLink, SaveOutcome,
};
use audigma_settings::Settings;

pub const BASE: &str = "schema_version = 1\n\n[output]\nbackend = \"alsa\"\ndevice = \"hw:0\"\n\n\
                        [target]\nformat = \"pcm\"\npcm_rate_hz = 192000\n";

/// A daemon that keeps one document and a revision, like `DaemonConfig` does.
pub struct FakeDaemon {
    state: Mutex<(Settings, u64)>,
    pub save_fails: AtomicBool,
    pub saves: Mutex<Vec<u64>>,
    /// The next this many `get` calls fail as if the daemon did not answer.
    pub unreachable_gets: AtomicU32,
    /// Applies (and dry runs) are refused with this error while it is set.
    pub refuse: Mutex<Option<ConfigError>>,
    /// The config file's settings: the base, then what `save` wrote.
    file: Mutex<Settings>,
    /// Reported instead of the comparison of `file` (a missing or unusable file).
    pub file_override: Mutex<Option<FileComparison>>,
}

impl FakeDaemon {
    pub fn new() -> Arc<Self> {
        Self::with("")
    }

    /// A daemon whose document is the base followed by `extra`.
    pub fn with(extra: &str) -> Arc<Self> {
        let doc = format!("{BASE}{extra}");
        Arc::new(Self {
            state: Mutex::new((Settings::from_toml_str(&doc).unwrap(), 1)),
            save_fails: AtomicBool::new(false),
            saves: Mutex::new(Vec::new()),
            unreachable_gets: AtomicU32::new(0),
            refuse: Mutex::new(None),
            file: Mutex::new(Settings::from_toml_str(&doc).unwrap()),
            file_override: Mutex::new(None),
        })
    }

    /// Someone else applies `extra` below the base document.
    pub fn others_apply(&self, extra: &str) {
        let mut s = self.state.lock().unwrap();
        s.0 = Settings::from_toml_str(&format!("{BASE}{extra}")).unwrap();
        s.1 += 1;
    }

    /// `audigma config save` from another client: the file now holds what runs, and the
    /// revision does not change.
    pub fn saved_elsewhere(&self) {
        *self.file.lock().unwrap() = self.state.lock().unwrap().0.clone();
    }

    pub fn running(&self) -> (Settings, u64) {
        self.state.lock().unwrap().clone()
    }
}

impl LiveLink for FakeDaemon {
    fn wait(
        &self,
        since_revision: u64,
        timeout: std::time::Duration,
    ) -> Result<Option<ConfigDocument>, ConfigError> {
        let due = std::time::Instant::now() + timeout;
        loop {
            // A wait fails like a `get`: the unreachable counter is spent by either.
            let doc = self.get()?;
            if doc.revision != since_revision {
                return Ok(Some(doc));
            }
            if std::time::Instant::now() >= due {
                return Ok(None);
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    fn get(&self) -> Result<ConfigDocument, ConfigError> {
        let silent = self
            .unreachable_gets
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok();
        if silent {
            return Err(ConfigError::Unreachable("no answer".into()));
        }
        let (settings, revision) = self.running();
        Ok(ConfigDocument {
            desired_toml: toml::to_string(&settings).unwrap(),
            revision,
            config_path: "/etc/audigma/config.toml".into(),
            file: self
                .file_override
                .lock()
                .unwrap()
                .clone()
                .unwrap_or_else(|| FileComparison::Differs {
                    unsaved: self.file.lock().unwrap().diff(&settings),
                }),
            pending_restart: Vec::new(),
            build_id: "test".into(),
        })
    }

    fn apply(
        &self,
        toml: String,
        base_revision: u64,
        dry_run: bool,
    ) -> Result<ApplyReport, ConfigError> {
        let mut state = self.state.lock().unwrap();
        if let Some(e) = self.refuse.lock().unwrap().clone() {
            return Err(e);
        }
        if base_revision != state.1 {
            return Err(ConfigError::Conflict {
                revision: state.1,
                desired_toml: toml::to_string(&state.0).unwrap(),
            });
        }
        let new = Settings::from_toml_str(&toml)?;
        let changes = state.0.diff(&new);
        let applied = changes.iter().map(|c| c.tier).max();
        if !dry_run && !changes.is_empty() {
            state.0 = new;
            state.1 += 1;
        }
        Ok(ApplyReport {
            dry_run,
            changes,
            applied,
            deferred: false,
            pending_restart: Vec::new(),
            revision: state.1,
            rebuild_reasons: Vec::new(),
        })
    }

    fn save(&self, base_revision: u64) -> Result<SaveOutcome, ConfigError> {
        if self.save_fails.load(Ordering::SeqCst) {
            return Err(ConfigError::Failed("disk full".into()));
        }
        self.saves.lock().unwrap().push(base_revision);
        *self.file.lock().unwrap() = self.state.lock().unwrap().0.clone();
        Ok(SaveOutcome {
            path: "/etc/audigma/config.toml".into(),
            unchanged: false,
            backup: None,
            revision: base_revision,
        })
    }
}
