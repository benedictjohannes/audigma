//! StatusNotifierItem tray via `ksni` (blocking API, no async runtime).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use audigma_engine::{DaemonControlHandle, DaemonState};
use audigma_settings::SystrayMode;
use ksni::Orientation;
use ksni::blocking::{Handle, TrayMethods};
use ksni::menu::{MenuItem, RadioGroup, RadioItem, StandardItem, Submenu};

use super::model::{
    ConvolutionMenu, CrossfeedMenu, EqMenu, LoudnessMenu, MenuEntry, ScrollAccumulator, TrayAction,
    TrayModel, step_percent,
};
use super::{REFRESH_INTERVAL, TrayContext, perform};
use crate::live_config::DaemonConfig;

struct DaemonTray {
    id: String,
    model: TrayModel,
    control: DaemonControlHandle,
    ctx: TrayContext,
    /// Whether the config file changed on disk; refreshed each time the menu opens.
    file_changed: bool,
    /// EQ presets and selection; refreshed each time the menu opens.
    eq: EqMenu,
    /// Loudness switch and reference; refreshed each time the menu opens.
    loudness: LoudnessMenu,
    /// Crossfeed state; refreshed each time the menu opens.
    crossfeed: CrossfeedMenu,
    /// Convolution presets and selection; refreshed each time the menu opens.
    convolution: ConvolutionMenu,
    /// False while no StatusNotifierWatcher (tray host) is reachable.
    host_available: Arc<AtomicBool>,
    scroll: ScrollAccumulator,
}

impl DaemonTray {
    /// Mouse wheel over the icon: 2 % volume per notch; scrolling also unmutes. In `none` mode
    /// the volume is still kept (it drives loudness compensation) though never applied as gain.
    fn adjust_volume(&self, notches: i32) {
        let t = self.control.get_telemetry();
        self.control
            .set_volume_percent(step_percent(t.volume_percent, notches));
        if t.is_muted {
            self.control.set_muted(false);
        }
    }
}

impl ksni::Tray for DaemonTray {
    fn id(&self) -> String {
        self.id.clone()
    }

    fn title(&self) -> String {
        self.model.title()
    }

    fn icon_name(&self) -> String {
        self.model.icon_name().to_string()
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip {
            title: self.model.title(),
            description: self.model.status_line(),
            ..Default::default()
        }
    }

    fn scroll(&mut self, delta: i32, orientation: Orientation, _xdg_token: Option<String>) {
        if orientation != Orientation::Vertical {
            return;
        }
        let notches = self.scroll.push(delta);
        if notches != 0 {
            self.adjust_volume(notches);
        }
    }

    /// Middle-click: toggle mute.
    fn secondary_activate(&mut self, _x: i32, _y: i32, _xdg_token: Option<String>) {
        let t = self.control.get_telemetry();
        if t.state != DaemonState::Stopped {
            self.control.set_muted(!t.is_muted);
        }
    }

    fn tray_available(&self) {
        self.host_available.store(true, Ordering::Relaxed);
        tracing::info!(
            target: "audigma::daemon",
            event = "tray_host_online",
            "tray host available; icon registered"
        );
    }

    fn tray_unavailable(&self, reason: ksni::Error) -> bool {
        self.host_available.store(false, Ordering::Relaxed);
        tracing::info!(
            target: "audigma::daemon",
            event = "tray_host_offline",
            reason = ?reason,
            "no tray host; the icon appears when one starts"
        );
        true
    }

    fn menu_about_to_show(&mut self) {
        // A small file read, so it is cheap enough for the tray's executor.
        self.file_changed = self.ctx.config.file_changed_on_disk();
        let effective = self.ctx.config.effective();
        self.eq = EqMenu::from_settings(&effective);
        self.loudness = LoudnessMenu::from_settings(&effective);
        self.crossfeed = CrossfeedMenu::from_settings(&effective);
        self.convolution = ConvolutionMenu::from_settings(&effective);
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        menu_items(self.model.menu(
            self.file_changed,
            &self.eq,
            &self.loudness,
            &self.crossfeed,
            &self.convolution,
        ))
    }
}

/// The D-Bus menu treats `_` as an access-key marker and `__` as a literal underscore, so every
/// label shown as written passes through here.
fn menu_label(text: &str) -> String {
    text.replace('_', "__")
}

/// Runs `action` off the tray's thread: pause/resume and the editor start block for up to
/// seconds.
fn spawn_action(tray: &DaemonTray, action: TrayAction) {
    let ctx = tray.ctx.clone();
    std::thread::spawn(move || perform(&ctx, action));
}

fn menu_items(entries: Vec<MenuEntry>) -> Vec<MenuItem<DaemonTray>> {
    entries
        .into_iter()
        .map(|entry| match entry {
            MenuEntry::Status(text) => StandardItem {
                label: menu_label(&text),
                enabled: false,
                ..Default::default()
            }
            .into(),
            MenuEntry::Separator => MenuItem::Separator,
            MenuEntry::Action {
                label,
                action,
                enabled,
            } => StandardItem {
                label: menu_label(&label),
                enabled,
                activate: Box::new(move |tray: &mut DaemonTray, _xdg_token| {
                    spawn_action(tray, action.clone());
                }),
                ..Default::default()
            }
            .into(),
            MenuEntry::SubMenu {
                label,
                entries,
                enabled,
            } => Submenu {
                label: menu_label(&label),
                enabled,
                submenu: menu_items(entries),
                ..Default::default()
            }
            .into(),
            MenuEntry::Radio {
                options,
                selected,
                enabled,
            } => {
                let items = options
                    .iter()
                    .map(|option| RadioItem {
                        label: menu_label(&option.label),
                        enabled,
                        ..Default::default()
                    })
                    .collect();
                let actions: Vec<TrayAction> =
                    options.into_iter().map(|option| option.action).collect();
                RadioGroup {
                    selected,
                    select: Box::new(move |tray: &mut DaemonTray, index: usize, _xdg_token| {
                        let Some(action) = actions.get(index) else {
                            return;
                        };
                        // Show the choice at once; the menu is redrawn when this returns.
                        if let TrayAction::SetEq { slot, preset } = action {
                            tray.eq.select(*slot, preset.clone());
                        }
                        if let TrayAction::SetCrossfeed { enabled, variant } = action {
                            tray.crossfeed.select(*enabled, *variant);
                        }
                        if let TrayAction::SetConvolution { preset } = action {
                            tray.convolution.select(preset.clone());
                        }
                        spawn_action(tray, action.clone());
                    }),
                    options: items,
                }
                .into()
            }
        })
        .collect()
}

/// A registered tray plus the thread that pushes model changes to it.
pub(super) struct LinuxTray {
    host_available: Arc<AtomicBool>,
    handle: Handle<DaemonTray>,
    stop: Arc<AtomicBool>,
    refresher: Option<JoinHandle<()>>,
    #[cfg(feature = "web")]
    configurator: Arc<super::configurator::Configurator>,
}

impl LinuxTray {
    pub(super) fn start(
        mode: SystrayMode,
        instance: &str,
        control: &DaemonControlHandle,
        config: &Arc<DaemonConfig>,
    ) -> Result<Self, String> {
        let model = TrayModel::from_telemetry(instance, &control.get_telemetry());
        let host_available = Arc::new(AtomicBool::new(true));
        let tray = DaemonTray {
            id: format!("audigma-{instance}"),
            model,
            control: control.clone(),
            file_changed: false,
            eq: EqMenu::from_settings(&config.effective()),
            loudness: LoudnessMenu::from_settings(&config.effective()),
            crossfeed: CrossfeedMenu::from_settings(&config.effective()),
            convolution: ConvolutionMenu::from_settings(&config.effective()),
            ctx: TrayContext {
                control: control.clone(),
                config: Arc::clone(config),
                #[cfg(feature = "web")]
                configurator: Arc::new(super::configurator::Configurator::new(instance)),
            },
            host_available: Arc::clone(&host_available),
            scroll: ScrollAccumulator::default(),
        };
        #[cfg(feature = "web")]
        let configurator = Arc::clone(&tray.ctx.configurator);
        // `auto` tolerates a missing watcher/host: the icon appears when one shows up later.
        // `required` fails on a missing watcher or host.
        let handle = tray
            .assume_sni_available(mode == SystrayMode::Auto)
            // No callback uses the activation token, so do not delay them waiting for it.
            .xdg_token_timeout(Duration::ZERO)
            .spawn()
            .map_err(|e| format!("cannot register the tray icon: {e}"))?;

        let stop = Arc::new(AtomicBool::new(false));
        let refresher = {
            let handle = handle.clone();
            let stop = Arc::clone(&stop);
            let control = control.clone();
            let instance = instance.to_string();
            std::thread::Builder::new()
                .name("audigma-tray".into())
                .spawn(move || refresh_loop(handle, stop, control, instance))
                .map_err(|e| format!("cannot start the tray refresh thread: {e}"))?
        };
        Ok(Self {
            host_available,
            handle,
            stop,
            refresher: Some(refresher),
            #[cfg(feature = "web")]
            configurator,
        })
    }
}

impl LinuxTray {
    /// Whether a tray host accepted the icon (false while waiting for one to start).
    pub(super) fn host_available(&self) -> bool {
        self.host_available.load(Ordering::Relaxed)
    }
}

/// Pushes the model to the tray when it changed, at most once per `REFRESH_INTERVAL`.
fn refresh_loop(
    handle: Handle<DaemonTray>,
    stop: Arc<AtomicBool>,
    control: DaemonControlHandle,
    instance: String,
) {
    let mut last: Option<TrayModel> = None;
    while !stop.load(Ordering::Relaxed) && !handle.is_stopped() {
        let model = TrayModel::from_telemetry(&instance, &control.get_telemetry());
        if last.as_ref() != Some(&model) {
            let m = model.clone();
            if handle.update(move |t| t.model = m).is_none() {
                break;
            }
            last = Some(model);
        }
        std::thread::park_timeout(REFRESH_INTERVAL);
    }
}

impl Drop for LinuxTray {
    fn drop(&mut self) {
        #[cfg(feature = "web")]
        self.configurator.close();
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.refresher.take() {
            t.thread().unpark();
            let _ = t.join();
        }
        self.handle.shutdown().wait();
    }
}

#[cfg(test)]
mod tests {
    use super::menu_label;

    #[test]
    fn menu_label_doubles_underscores() {
        assert_eq!(menu_label("hd_650 a__b"), "hd__650 a____b");
        assert_eq!(menu_label("plain"), "plain");
    }
}
