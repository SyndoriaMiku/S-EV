//! Backend lifecycle: exactly one input backend is selected at a time.

use std::fmt;

use sev_config::{Backend, Config};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendError {
    HookStart(String),
    #[allow(dead_code)]
    HookStop(String),
    TsfStart(String),
    #[allow(dead_code)]
    TsfStop(String),
    KeyboardSettings(String),
}

impl fmt::Display for BackendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HookStart(message) => write!(f, "could not start Hook backend: {message}"),
            Self::HookStop(message) => write!(f, "could not stop Hook backend: {message}"),
            Self::TsfStart(message) => write!(f, "could not activate TSF backend: {message}"),
            Self::TsfStop(message) => write!(f, "could not stop TSF backend: {message}"),
            Self::KeyboardSettings(message) => {
                write!(f, "could not open Windows keyboard settings: {message}")
            }
        }
    }
}

impl std::error::Error for BackendError {}

pub const TSF_NOT_ENABLED_ACTION: &str = "TSF mode selected, but the S-EV Vietnamese keyboard is not enabled. Open Windows Settings > Time & language > Language & region > Keyboards, add/enable S-EV Vietnamese under English (United States), then switch to S-EV.";

/// OS-facing backend operations. Fake implementations are used in tests.
pub trait BackendOps {
    fn start_hook(&mut self, config: &Config) -> Result<(), BackendError>;
    fn stop_hook(&mut self) -> Result<(), BackendError>;
    fn start_tsf(&mut self, config: &Config) -> Result<(), BackendError>;
    fn stop_tsf(&mut self) -> Result<(), BackendError>;
    fn tip_enabled(&mut self) -> bool;
    fn open_keyboard_settings(&mut self) -> Result<(), BackendError>;
    fn take_hook_notice(&mut self) -> Option<String> {
        None
    }
}

pub struct BackendManager<O: BackendOps = SystemOps> {
    ops: O,
    active: Option<Backend>,
    last_backend: Option<Backend>,
    notice: Option<String>,
}

impl<O: BackendOps> BackendManager<O> {
    pub fn new(ops: O) -> Self {
        Self {
            ops,
            active: None,
            last_backend: None,
            notice: None,
        }
    }

    pub fn active(&self) -> Option<Backend> {
        self.active
    }

    pub fn take_notice(&mut self) -> Option<String> {
        self.notice.take().or_else(|| self.ops.take_hook_notice())
    }

    pub fn open_keyboard_settings(&mut self) -> Result<(), BackendError> {
        self.ops.open_keyboard_settings()
    }

    pub fn apply(&mut self, config: &Config) -> Result<(), BackendError> {
        self.notice = None;
        if let Some(active) = self.active.take() {
            let stopped = match active {
                Backend::Hook => self.ops.stop_hook(),
                Backend::Tsf => self.ops.stop_tsf(),
            };
            if let Err(error) = stopped {
                self.active = Some(active);
                return Err(error);
            }
        }
        if !config.enabled {
            self.last_backend = Some(config.backend);
            return Ok(());
        }
        let explicit_tsf_switch = config.backend == Backend::Tsf
            && self
                .last_backend
                .is_some_and(|previous| previous != Backend::Tsf);
        match config.backend {
            Backend::Hook => {
                self.ops.start_hook(config)?;
                self.active = Some(Backend::Hook);
            }
            Backend::Tsf => {
                // TSF runs inside each target process and rereads sev.json after the caller saves it.
                // This manager only records that TSF is the selected backend.
                self.ops
                    .start_tsf(config)
                    .map_err(|err| BackendError::TsfStart(err.to_string()))?;
                self.active = Some(Backend::Tsf);
                if !self.ops.tip_enabled() {
                    let opened = if explicit_tsf_switch {
                        Some(self.ops.open_keyboard_settings())
                    } else {
                        None
                    };
                    self.notice = Some(match opened {
                        Some(Ok(())) => TSF_NOT_ENABLED_ACTION.to_owned(),
                        Some(Err(error)) => format!(
                            "{TSF_NOT_ENABLED_ACTION} (Could not open Windows keyboard settings: {error})"
                        ),
                        None => TSF_NOT_ENABLED_ACTION.to_owned(),
                    });
                }
            }
        }
        self.last_backend = Some(config.backend);
        Ok(())
    }
}

pub struct SystemOps {
    hook: Option<sev_hook::HookController>,
    hook_notice: std::sync::Arc<std::sync::Mutex<Option<String>>>,
}

impl SystemOps {
    pub fn new() -> Self {
        Self {
            hook: None,
            hook_notice: std::sync::Arc::new(std::sync::Mutex::new(None)),
        }
    }
}

impl Default for SystemOps {
    fn default() -> Self {
        Self::new()
    }
}

impl BackendOps for SystemOps {
    fn start_hook(&mut self, config: &Config) -> Result<(), BackendError> {
        let shared = std::sync::Arc::new(std::sync::RwLock::new(config.clone()));
        let slot = std::sync::Arc::clone(&self.hook_notice);
        let controller = sev_hook::HookController::start_with_notice(shared, move |message| {
            if let Ok(mut slot) = slot.lock() {
                *slot = Some(message);
            }
        })
        .map_err(|err| BackendError::HookStart(err.to_string()))?;
        self.hook = Some(controller);
        Ok(())
    }

    fn stop_hook(&mut self) -> Result<(), BackendError> {
        if let Some(mut controller) = self.hook.take() {
            controller.stop();
        }
        Ok(())
    }

    fn start_tsf(&mut self, _config: &Config) -> Result<(), BackendError> {
        // Config was already saved before apply; each TSF process rereads it and activates itself.
        Ok(())
    }

    fn stop_tsf(&mut self) -> Result<(), BackendError> {
        // The tray process hosts no TSF object; TSF processes stop processing after rereading the
        // saved config (backend != tsf or disabled).
        Ok(())
    }

    fn tip_enabled(&mut self) -> bool {
        sev_tsf::tip_enabled()
    }

    fn take_hook_notice(&mut self) -> Option<String> {
        self.hook_notice
            .lock()
            .ok()
            .and_then(|mut slot| slot.take())
    }

    fn open_keyboard_settings(&mut self) -> Result<(), BackendError> {
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        use windows::core::w;
        // SAFETY: all strings are static null-terminated UTF-16 and the call has no outlives needs.
        let result = unsafe {
            ShellExecuteW(
                None,
                w!("open"),
                w!("ms-settings:keyboard"),
                windows::core::PCWSTR::null(),
                windows::core::PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        let code = result.0 as isize;
        if code > 32 {
            Ok(())
        } else {
            Err(BackendError::KeyboardSettings(format!(
                "ShellExecuteW returned {code}"
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use sev_config::{Backend, Config};

    use super::{BackendError, BackendManager, BackendOps, TSF_NOT_ENABLED_ACTION};

    #[derive(Default)]
    struct FakeOps {
        events: Vec<&'static str>,
        active_hook: bool,
        active_tsf: bool,
        tip_registered: bool,
        tip_enabled: bool,
        fail_stop_hook: bool,
        fail_stop_tsf: bool,
        fail_start_hook: bool,
        fail_open_settings: bool,
        hook_notice: Option<String>,
    }

    impl BackendOps for FakeOps {
        fn start_hook(&mut self, _config: &Config) -> Result<(), BackendError> {
            assert!(!self.active_hook && !self.active_tsf, "Hook overlapped");
            self.events.push("start_hook");
            if self.fail_start_hook {
                return Err(BackendError::HookStart("fake".into()));
            }
            self.active_hook = true;
            Ok(())
        }

        fn stop_hook(&mut self) -> Result<(), BackendError> {
            self.events.push("stop_hook");
            if self.fail_stop_hook {
                return Err(BackendError::HookStop("fake".into()));
            }
            assert!(self.active_hook, "stopping inactive Hook");
            self.active_hook = false;
            Ok(())
        }

        fn start_tsf(&mut self, _config: &Config) -> Result<(), BackendError> {
            assert!(!self.active_hook && !self.active_tsf, "TSF overlapped");
            assert!(!self.active_hook, "Hook still active while starting TSF");
            self.events.push("start_tsf");
            self.active_tsf = true;
            Ok(())
        }

        fn stop_tsf(&mut self) -> Result<(), BackendError> {
            self.events.push("stop_tsf");
            if self.fail_stop_tsf {
                return Err(BackendError::TsfStop("fake".into()));
            }
            assert!(self.active_tsf, "stopping inactive TSF");
            self.active_tsf = false;
            Ok(())
        }

        fn tip_enabled(&mut self) -> bool {
            self.tip_enabled
        }

        fn open_keyboard_settings(&mut self) -> Result<(), BackendError> {
            self.events.push("open_keyboard_settings");
            if self.fail_open_settings {
                return Err(BackendError::KeyboardSettings("fake".into()));
            }
            Ok(())
        }

        fn take_hook_notice(&mut self) -> Option<String> {
            self.hook_notice.take()
        }
    }

    fn hook_config() -> Config {
        Config {
            enabled: true,
            backend: Backend::Hook,
            ..Config::default()
        }
    }

    fn tsf_config() -> Config {
        Config {
            enabled: true,
            backend: Backend::Tsf,
            ..Config::default()
        }
    }

    #[test]
    fn hook_is_stopped_before_tsf_selection_applies() {
        let ops = FakeOps {
            tip_enabled: true,
            ..Default::default()
        };
        let mut manager = BackendManager::new(ops);
        manager.apply(&hook_config()).unwrap();
        manager.apply(&tsf_config()).unwrap();
        assert_eq!(manager.ops.events, ["start_hook", "stop_hook", "start_tsf"]);
        assert_eq!(manager.active(), Some(Backend::Tsf));
        assert!(!manager.ops.active_hook && manager.ops.active_tsf);
        assert_eq!(manager.take_notice(), None);
        assert!(!manager.ops.events.contains(&"open_keyboard_settings"));
    }

    #[test]
    fn tsf_is_stopped_before_hook_selection_applies() {
        let ops = FakeOps {
            tip_enabled: true,
            ..Default::default()
        };
        let mut manager = BackendManager::new(ops);
        manager.apply(&tsf_config()).unwrap();
        manager.apply(&hook_config()).unwrap();
        assert_eq!(manager.ops.events, ["start_tsf", "stop_tsf", "start_hook"]);
        assert_eq!(manager.active(), Some(Backend::Hook));
        assert!(manager.ops.active_hook && !manager.ops.active_tsf);
    }

    #[test]
    fn tip_enabled_state_does_not_imply_active_processing() {
        let ops = FakeOps {
            tip_enabled: true,
            ..Default::default()
        };
        let mut manager = BackendManager::new(ops);
        manager.apply(&hook_config()).unwrap();
        assert_eq!(manager.active(), Some(Backend::Hook));
        assert_eq!(manager.ops.events, ["start_hook"]);

        let disabled_tsf = Config {
            enabled: false,
            backend: Backend::Tsf,
            ..Config::default()
        };
        manager.apply(&disabled_tsf).unwrap();
        assert_eq!(manager.active(), None);
        assert_eq!(manager.ops.events, ["start_hook", "stop_hook"]);
        assert!(!manager.ops.active_hook && !manager.ops.active_tsf);
    }

    #[test]
    fn registered_but_disabled_tip_is_not_treated_as_enabled() {
        let ops = FakeOps {
            tip_registered: true,
            tip_enabled: false,
            ..Default::default()
        };
        let mut manager = BackendManager::new(ops);
        manager.apply(&hook_config()).unwrap();
        manager.apply(&tsf_config()).unwrap();
        assert!(manager.ops.tip_registered);
        assert_eq!(
            manager.ops.events,
            [
                "start_hook",
                "stop_hook",
                "start_tsf",
                "open_keyboard_settings"
            ]
        );
        assert!(manager.take_notice().is_some());
    }

    #[test]
    fn switching_to_tsf_opens_keyboard_settings_when_tip_missing_and_sets_action_notice() {
        let mut manager = BackendManager::new(FakeOps::default());
        manager.apply(&hook_config()).unwrap();
        manager.apply(&tsf_config()).unwrap();
        assert_eq!(
            manager.ops.events,
            [
                "start_hook",
                "stop_hook",
                "start_tsf",
                "open_keyboard_settings"
            ]
        );
        let notice = manager.take_notice().unwrap();
        assert_eq!(notice, TSF_NOT_ENABLED_ACTION);
        assert!(notice.contains("Windows Settings"));
        assert!(notice.contains("S-EV"));
        assert!(notice.contains("not enabled"));
        assert_eq!(manager.take_notice(), None);
    }

    #[test]
    fn switching_to_tsf_with_tip_enabled_does_not_open_settings() {
        let ops = FakeOps {
            tip_enabled: true,
            ..Default::default()
        };
        let mut manager = BackendManager::new(ops);
        manager.apply(&tsf_config()).unwrap();
        assert_eq!(manager.ops.events, ["start_tsf"]);
        assert_eq!(manager.take_notice(), None);
    }

    #[test]
    fn keyboard_settings_open_failure_is_surfaced_in_notice() {
        let ops = FakeOps {
            fail_open_settings: true,
            ..Default::default()
        };
        let mut manager = BackendManager::new(ops);
        manager.apply(&hook_config()).unwrap();
        manager.apply(&tsf_config()).unwrap();
        let notice = manager.take_notice().unwrap();
        assert!(notice.contains(TSF_NOT_ENABLED_ACTION));
        assert!(notice.contains("Could not open Windows keyboard settings"));
    }

    #[test]
    fn switching_to_tsf_opens_keyboard_settings_only_once_per_backend_switch() {
        let mut manager = BackendManager::new(FakeOps::default());
        manager.apply(&tsf_config()).unwrap();
        assert_eq!(
            manager.ops.events,
            ["start_tsf"],
            "startup config is not an explicit backend switch"
        );
        assert!(manager.take_notice().is_some());
        manager.apply(&hook_config()).unwrap();
        manager.apply(&tsf_config()).unwrap();
        manager.apply(&tsf_config()).unwrap();
        assert_eq!(
            manager.ops.events,
            [
                "start_tsf",
                "stop_tsf",
                "start_hook",
                "stop_hook",
                "start_tsf",
                "open_keyboard_settings",
                "stop_tsf",
                "start_tsf"
            ]
        );
        assert!(
            manager.take_notice().is_some(),
            "action notice remains while TSF/TIP is disabled"
        );
    }

    #[test]
    fn disabled_config_stops_active_backend_and_starts_none() {
        let mut manager = BackendManager::new(FakeOps::default());
        manager.apply(&hook_config()).unwrap();
        let disabled = Config {
            enabled: false,
            ..hook_config()
        };
        manager.apply(&disabled).unwrap();
        assert_eq!(manager.ops.events, ["start_hook", "stop_hook"]);
        assert_eq!(manager.active(), None);
    }

    #[test]
    fn failed_stop_does_not_start_selected_backend() {
        let mut manager = BackendManager::new(FakeOps::default());
        manager.apply(&hook_config()).unwrap();
        manager.ops.fail_stop_hook = true;
        let error = manager.apply(&tsf_config()).unwrap_err();
        assert!(matches!(error, BackendError::HookStop(_)));
        assert_eq!(manager.ops.events, ["start_hook", "stop_hook"]);
        assert_eq!(manager.active(), Some(Backend::Hook));
        assert!(manager.ops.active_hook && !manager.ops.active_tsf);
    }

    #[test]
    fn failed_hook_start_leaves_no_active_backend() {
        let ops = FakeOps {
            fail_start_hook: true,
            ..Default::default()
        };
        let mut manager = BackendManager::new(ops);
        let error = manager.apply(&hook_config()).unwrap_err();
        assert!(matches!(error, BackendError::HookStart(_)));
        assert_eq!(manager.active(), None);
    }

    #[test]
    fn reapplying_same_backend_stops_old_before_starting_new() {
        let mut manager = BackendManager::new(FakeOps::default());
        manager.apply(&hook_config()).unwrap();
        manager.apply(&hook_config()).unwrap();
        assert_eq!(
            manager.ops.events,
            ["start_hook", "stop_hook", "start_hook"]
        );
        assert_eq!(manager.active(), Some(Backend::Hook));
    }

    #[test]
    fn manager_surfaces_hook_watchdog_notice_through_take_notice() {
        let ops = FakeOps {
            hook_notice: Some("S-EV re-registered the hook after Windows removed it".into()),
            ..Default::default()
        };
        let mut manager = BackendManager::new(ops);
        assert_eq!(
            manager.take_notice().as_deref(),
            Some("S-EV re-registered the hook after Windows removed it")
        );
        assert_eq!(manager.take_notice(), None);
    }

    #[test]
    fn open_keyboard_settings_is_forwarded_to_backend_ops() {
        let mut manager = BackendManager::new(FakeOps::default());
        manager.open_keyboard_settings().unwrap();
        assert_eq!(manager.ops.events, ["open_keyboard_settings"]);
        manager.ops.fail_open_settings = true;
        let error = manager.open_keyboard_settings().unwrap_err();
        assert!(matches!(error, BackendError::KeyboardSettings(_)));
    }

    #[test]
    fn switching_away_from_tsf_clears_previous_notice() {
        let mut manager = BackendManager::new(FakeOps::default());
        manager.apply(&tsf_config()).unwrap();
        assert!(manager.take_notice().is_some());
        manager.apply(&tsf_config()).unwrap();
        manager.apply(&hook_config()).unwrap();
        assert_eq!(manager.take_notice(), None);
    }
}
