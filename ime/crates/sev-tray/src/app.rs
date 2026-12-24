//! Tray icon, settings window, and runtime wiring.

use std::path::{Path, PathBuf};
use std::time::Duration;

use eframe::egui;
use sev_config::{Backend, Config};
use sev_hook::ElevationError;
use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::backend::{BackendManager, BackendOps, SystemOps};
use crate::settings::{
    ForegroundTracker, HotkeyApi, HotkeyController, SettingsController, SettingsDraft,
    SystemHotkeyApi, foreground_app_name, resolve_config_path, tooltip_detail, tray_tooltip,
};
use crate::single_instance::{
    InstanceBackend, RestartOutcome, SingleInstance, TrayInstance, WindowsInstanceBackend,
};
use crate::tsf_admin::{self, SystemTsfAdmin, TsfAdminAction, TsfAdminOps, TsfState};

const MENU_SETTINGS: &str = "sev-open-settings";
const MENU_TOGGLE: &str = "sev-toggle-input";
const MENU_EXIT: &str = "sev-exit";

struct MenuIds {
    settings: MenuId,
    toggle: MenuId,
    exit: MenuId,
}

impl Default for MenuIds {
    fn default() -> Self {
        Self {
            settings: MenuId::new(MENU_SETTINGS),
            toggle: MenuId::new(MENU_TOGGLE),
            exit: MenuId::new(MENU_EXIT),
        }
    }
}

fn create_tray() -> Result<(TrayIcon, MenuIds), String> {
    let menu = Menu::new();
    let settings = MenuItem::with_id(MENU_SETTINGS, "Open settings", true, None);
    let toggle = MenuItem::with_id(MENU_TOGGLE, "Toggle Vietnamese input", true, None);
    let separator = PredefinedMenuItem::separator();
    let exit = MenuItem::with_id(MENU_EXIT, "Exit", true, None);
    menu.append_items(&[&settings, &toggle, &separator, &exit])
        .map_err(|err| format!("could not build tray menu: {err}"))?;
    let ids = MenuIds {
        settings: settings.id().clone(),
        toggle: toggle.id().clone(),
        exit: exit.id().clone(),
    };

    let mut rgba = vec![0u8; 16 * 16 * 4];
    for y in 0..16 {
        for x in 0..16 {
            let index = (y * 16 + x) * 4;
            let inside = (4..12).contains(&x) && (4..12).contains(&y);
            let (r, g, b) = if inside {
                (255, 255, 255)
            } else {
                (24, 94, 180)
            };
            rgba[index] = r;
            rgba[index + 1] = g;
            rgba[index + 2] = b;
            rgba[index + 3] = 255;
        }
    }
    let icon = Icon::from_rgba(rgba, 16, 16)
        .map_err(|err| format!("could not create tray icon: {err}"))?;
    let tray = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("S-EV IME")
        .with_icon(icon)
        .build()
        .map_err(|err| format!("could not create tray icon: {err}"))?;
    Ok((tray, ids))
}

fn apply_services_with_diagnostic<H: HotkeyApi, O: BackendOps>(
    hotkeys: &mut HotkeyController<H>,
    backend: &mut BackendManager<O>,
    config: &Config,
) -> Result<Option<String>, String> {
    let diagnostic = hotkeys
        .apply_configured(config.toggle_hotkey.as_deref())
        .map_err(|error| error.to_string())?;
    backend.apply(config).map_err(|error| error.to_string())?;
    Ok(diagnostic)
}

fn apply_services<H: HotkeyApi, O: BackendOps>(
    hotkeys: &mut HotkeyController<H>,
    backend: &mut BackendManager<O>,
    config: &Config,
) -> Result<(), String> {
    apply_services_with_diagnostic(hotkeys, backend, config).map(|_| ())
}

fn tooltip_text(config: &Config, error: Option<&str>, status: Option<&str>) -> String {
    tray_tooltip(config, tooltip_detail(error, status))
}

fn open_keyboard_settings_action<O: BackendOps>(
    backend: &mut BackendManager<O>,
    error: &mut Option<String>,
    status: &mut Option<String>,
) {
    match backend.open_keyboard_settings() {
        Ok(()) => {
            *error = None;
            *status = Some("Opened Windows keyboard settings.".to_owned());
        }
        Err(err) => *error = Some(err.to_string()),
    }
}

#[allow(clippy::too_many_arguments)]
fn restart_elevated_with_services<B, H, O, F>(
    instance: &mut SingleInstance<B>,
    hotkeys: &mut HotkeyController<H>,
    backend: &mut BackendManager<O>,
    config: &Config,
    exe: &Path,
    launch: F,
) -> RestartOutcome
where
    B: InstanceBackend,
    H: HotkeyApi,
    O: BackendOps,
    F: FnOnce(&Path) -> Result<(), ElevationError>,
{
    if !instance.is_held() {
        return RestartOutcome::Failed {
            message: "cannot restart elevated because this process does not own the single-instance guard."
                .to_owned(),
        };
    }
    if config.backend != Backend::Hook {
        return RestartOutcome::Failed {
            message: "Restart as Administrator is only available when the saved backend is Hook."
                .to_owned(),
        };
    }
    if let Err(error) = sev_hook::elevation_request(exe) {
        return RestartOutcome::Failed {
            message: error.to_string(),
        };
    }

    hotkeys.pause();
    let mut paused = config.clone();
    paused.enabled = false;
    if let Err(error) = backend.apply(&paused) {
        let mut message = format!("could not stop input backend before restart: {error}");
        if let Err(restore) = apply_services(hotkeys, backend, config) {
            message = format!("{message}; {restore}");
        }
        return RestartOutcome::Failed { message };
    }

    match instance.restart_elevated(exe, launch) {
        RestartOutcome::Launched => RestartOutcome::Launched,
        RestartOutcome::StayedAlive { message } => {
            if !instance.is_held() {
                return RestartOutcome::Failed {
                    message: format!(
                        "{message} Input services remain stopped because this process no longer owns the single-instance guard; this tray will exit to avoid a duplicate instance."
                    ),
                };
            }
            match apply_services(hotkeys, backend, config) {
                Ok(()) => RestartOutcome::StayedAlive { message },
                Err(error) => RestartOutcome::StayedAlive {
                    message: format!("{message} Could not restore input services: {error}"),
                },
            }
        }
        RestartOutcome::Failed { message } => {
            if instance.is_held() {
                match apply_services(hotkeys, backend, config) {
                    Ok(()) => RestartOutcome::Failed { message },
                    Err(error) => RestartOutcome::Failed {
                        message: format!("{message} Could not restore input services: {error}"),
                    },
                }
            } else {
                RestartOutcome::Failed {
                    message: format!(
                        "{message} Input services remain stopped because this process no longer owns the single-instance guard; this tray will exit to avoid a duplicate instance."
                    ),
                }
            }
        }
    }
}

struct TrayApp {
    controller: SettingsController,
    draft: SettingsDraft,
    backend: BackendManager<SystemOps>,
    hotkeys: HotkeyController<SystemHotkeyApi>,
    hotkey_events: std::sync::mpsc::Receiver<()>,
    instance: TrayInstance,
    foreground: ForegroundTracker,
    exe: PathBuf,
    tsf_admin: SystemTsfAdmin,
    tsf_state: TsfState,
    tray: Option<TrayIcon>,
    menu_ids: MenuIds,
    window_visible: bool,
    shutdown: bool,
    error: Option<String>,
    status: Option<String>,
}

impl TrayApp {
    fn update_tooltip(&mut self, config: &Config) {
        let text = tooltip_text(config, self.error.as_deref(), self.status.as_deref());
        if let Some(tray) = &self.tray {
            let _ = tray.set_tooltip(Some(text));
        }
    }

    fn commit(&mut self, next: &SettingsDraft) -> Option<Config> {
        let Self {
            controller,
            draft,
            backend,
            hotkeys,
            error,
            status,
            ..
        } = self;
        let result = controller.commit(next, |config| apply_services(hotkeys, backend, config));
        match result {
            Ok(config) => {
                *draft = SettingsDraft::from_config(&config);
                *error = None;
                let notice = backend.take_notice();
                *status = Some(
                    notice.unwrap_or_else(|| format!("Saved {}", controller.path().display())),
                );
                Some(config)
            }
            Err(err) => {
                *error = Some(err.to_string());
                let notice = backend.take_notice();
                if let Some(notice) = notice {
                    *status = Some(notice);
                }
                None
            }
        }
    }

    fn save_draft(&mut self) {
        let next = self.draft.clone();
        let saved = self.commit(&next);
        let config = saved.unwrap_or_else(|| self.controller.config().clone());
        self.update_tooltip(&config);
    }

    fn toggle_enabled(&mut self) {
        let outcome = {
            let Self {
                controller,
                draft,
                backend,
                hotkeys,
                error,
                status,
                ..
            } = self;
            match controller
                .toggle_enabled(draft, |config| apply_services(hotkeys, backend, config))
            {
                Ok(config) => {
                    *error = None;
                    let notice = backend.take_notice();
                    *status = Some(notice.unwrap_or_else(|| {
                        if config.enabled {
                            "Vietnamese input enabled".to_owned()
                        } else {
                            "Vietnamese input disabled".to_owned()
                        }
                    }));
                    Some(config)
                }
                Err(err) => {
                    *error = Some(err.to_string());
                    let notice = backend.take_notice();
                    if let Some(notice) = notice {
                        *status = Some(notice);
                    }
                    None
                }
            }
        };
        let tooltip_config = outcome.unwrap_or_else(|| self.controller.config().clone());
        self.update_tooltip(&tooltip_config);
    }

    fn request_restart_elevated(&mut self, ctx: &egui::Context) {
        if !self.controller.restart_elevated_available() {
            self.error = Some(
                "Restart as Administrator is only available when the saved backend is Hook."
                    .to_owned(),
            );
            return;
        }
        let exe = self.exe.clone();
        let current = self.controller.config().clone();
        let outcome = restart_elevated_with_services(
            &mut self.instance,
            &mut self.hotkeys,
            &mut self.backend,
            &current,
            &exe,
            sev_hook::relaunch_elevated,
        );
        match outcome {
            RestartOutcome::Launched => {
                self.shutdown = true;
                self.status = Some("Restarting with Administrator privileges...".to_owned());
                self.error = None;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            RestartOutcome::StayedAlive { message } => {
                self.error = Some(message);
            }
            RestartOutcome::Failed { message } => {
                self.error = Some(message.clone());
                if !self.instance.is_held() {
                    eprintln!("S-EV tray: {message}");
                    self.shutdown = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
    }

    fn show_settings(&mut self, ctx: &egui::Context) {
        self.tsf_state = self.tsf_admin.state();
        self.window_visible = true;
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    }

    fn perform_tsf_admin_action(&mut self, action: TsfAdminAction) {
        match tsf_admin::perform_action(&mut self.tsf_admin, action) {
            Ok(message) => {
                self.error = None;
                self.status = Some(message);
            }
            Err(error) => self.error = Some(error),
        }
        self.tsf_state = self.tsf_admin.state();
        let config = self.controller.config().clone();
        self.update_tooltip(&config);
    }

    fn handle_tray_events(&mut self, ctx: &egui::Context) {
        let mut open = false;
        let mut toggle = false;
        let mut exit = false;
        while let Ok(event) = MenuEvent::receiver().try_recv() {
            if event.id == self.menu_ids.settings {
                open = true;
            } else if event.id == self.menu_ids.toggle {
                toggle = true;
            } else if event.id == self.menu_ids.exit {
                exit = true;
            }
        }
        while let Ok(event) = TrayIconEvent::receiver().try_recv() {
            if let TrayIconEvent::Click {
                button: tray_icon::MouseButton::Left,
                button_state: tray_icon::MouseButtonState::Up,
                ..
            } = event
            {
                open = true;
            }
        }
        if open {
            self.show_settings(ctx);
        }
        if toggle {
            self.toggle_enabled();
        }
        if exit {
            self.shutdown = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    fn handle_hotkey_events(&mut self) {
        let mut toggled = false;
        while self.hotkey_events.try_recv().is_ok() {
            toggled = true;
        }
        if toggled {
            self.toggle_enabled();
        }
    }

    fn draw_settings(&mut self, root_ui: &mut egui::Ui) {
        let ctx = root_ui.ctx().clone();
        let mut save = false;
        let mut restart = false;
        let mut open_keyboard = false;
        let mut tsf_action = None;
        {
            let Self {
                controller,
                draft,
                backend,
                hotkeys,
                foreground,
                error,
                status,
                tsf_state,
                ..
            } = self;
            egui::CentralPanel::default().show(root_ui, |ui| {
                ui.heading("S-EV Settings");
                let active = match backend.active() {
                    Some(Backend::Hook) => "Hook",
                    Some(Backend::Tsf) => "TSF",
                    None => "none",
                };
                let registered = hotkeys
                    .current()
                    .map_or("none", |hotkey| hotkey.label.as_str());
                ui.label(format!(
                    "Active backend: {active} | Registered hotkey: {registered}"
                ));
                ui.label(format!("Config file: {}", controller.path().display()));
                ui.label(
                "sev.json is portable and lives beside sev-tray.exe. Keep that folder writable; \
                 a failed save leaves the previous config unchanged.",
            );
                if let Some(diagnostic) = controller.diagnostic() {
                    ui.colored_label(egui::Color32::YELLOW, diagnostic);
                }
                if let Some(message) = error.as_ref() {
                    ui.colored_label(egui::Color32::from_rgb(255, 110, 110), message);
                }
                if let Some(message) = status.as_ref() {
                    ui.colored_label(egui::Color32::LIGHT_GREEN, message);
                }
                ui.separator();

                ui.checkbox(&mut draft.enabled, "Enable Vietnamese input");
                ui.horizontal(|ui| {
                    ui.label("Backend:");
                    ui.selectable_value(&mut draft.backend, Backend::Hook, "Hook");
                    ui.selectable_value(&mut draft.backend, Backend::Tsf, "TSF");
                });
                match draft.backend {
                    Backend::Hook => {
                        ui.label(
                            "Hook: low-level keyboard hook inside the tray. Works without TSF \
                         registration; Administrator apps need the tray to run as Administrator.",
                        );
                    }
                    Backend::Tsf => {
                        ui.label(
                            "TSF: system text service. Add S-EV in Windows keyboard settings and \
                         select it; only one backend runs at a time.",
                        );
                    }
                }

                ui.horizontal(|ui| {
                    ui.label("Toggle hotkey:");
                    ui.text_edit_singleline(&mut draft.toggle_hotkey);
                });
                ui.label("Optional, empty means off. Examples: Ctrl+Shift+V, Alt+F8, or F8.");

                ui.separator();
                ui.label("Excluded apps receive keys unchanged:");
                let mut remove_index = None;
                for (index, app) in draft.excluded_apps.iter().enumerate() {
                    ui.horizontal(|ui| {
                        ui.monospace(app);
                        if ui.button("Remove").clicked() {
                            remove_index = Some(index);
                        }
                    });
                }
                if let Some(index) = remove_index {
                    draft.remove_exclusion(index);
                }
                ui.horizontal(|ui| {
                    let response = ui.text_edit_singleline(&mut draft.new_exclusion);
                    let enter = response.lost_focus()
                        && ui.input(|input| input.key_pressed(egui::Key::Enter));
                    if ui.button("Add").clicked() || enter {
                        if let Err(err) = draft.add_new_exclusion() {
                            *error = Some(err.to_string());
                        } else {
                            *error = None;
                        }
                    }
                });
                if ui.button("Add foreground app").clicked() {
                    match foreground.last_app().map(str::to_owned) {
                        Some(name) => match draft.add_foreground_exclusion(&name) {
                            Ok(()) => *error = None,
                            Err(err) => *error = Some(err.to_string()),
                        },
                        None => *error = Some(
                            "No previously active app is available yet. Switch to the app you want to exclude, then return here."
                                .to_owned(),
                        ),
                    }
                }

                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("Save settings").clicked() {
                        save = true;
                    }
                });
                if ui.button("Open Windows keyboard settings").clicked() {
                    open_keyboard = true;
                }
                ui.separator();
                ui.label("TSF text service registration");
                ui.label(format!("TSF status: {}", tsf_admin::state_label(*tsf_state)));
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(
                            !tsf_state.registered,
                            egui::Button::new("Register TSF (Administrator)"),
                        )
                        .clicked()
                    {
                        tsf_action = Some(TsfAdminAction::Register);
                    }
                    if ui
                        .add_enabled(
                            tsf_state.registered,
                            egui::Button::new("Unregister TSF (Administrator)"),
                        )
                        .clicked()
                    {
                        tsf_action = Some(TsfAdminAction::Unregister);
                    }
                });
                ui.label(
                    "Windows shows a UAC prompt. Keep sev_tsf.dll in this folder after registration.",
                );
                if controller.restart_elevated_available() {
                    ui.separator();
                    ui.label(
                        "Hook can type into Administrator windows only when the tray runs as \
                     Administrator. Windows shows a UAC prompt.",
                    );
                    if ui.button("Restart as Administrator").clicked() {
                        restart = true;
                    }
                }
            });
        }
        if save {
            self.save_draft();
        }
        if restart {
            self.request_restart_elevated(&ctx);
        }
        if open_keyboard {
            open_keyboard_settings_action(&mut self.backend, &mut self.error, &mut self.status);
        }
        if let Some(action) = tsf_action {
            self.perform_tsf_admin_action(action);
        }
    }
}

impl eframe::App for TrayApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.foreground.observe(foreground_app_name().as_deref());
        self.handle_tray_events(ctx);
        self.handle_hotkey_events();
        if let Some(notice) = self.backend.take_notice() {
            self.status = Some(notice);
            let config = self.controller.config().clone();
            self.update_tooltip(&config);
        }
        if ctx.input(|input| input.viewport().close_requested()) && !self.shutdown {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            self.window_visible = false;
        }
        ctx.request_repaint_after(Duration::from_millis(100));
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if self.window_visible && !self.shutdown {
            self.draw_settings(ui);
        }
    }
}

pub fn run() -> Result<(), String> {
    let exe =
        std::env::current_exe().map_err(|err| format!("could not locate sev-tray.exe: {err}"))?;
    let config_path = resolve_config_path(&exe);

    let mut instance = TrayInstance::new(WindowsInstanceBackend::new());
    instance.acquire_or_message()?;

    let (controller, draft, _diagnostic) = SettingsController::open(config_path);
    let (hotkey_api, hotkey_events) = SystemHotkeyApi::new();
    let hotkeys = HotkeyController::new(hotkey_api);
    let backend = BackendManager::new(SystemOps::new());
    let mut tsf_admin = SystemTsfAdmin::new(exe.clone());
    let tsf_state = tsf_admin.state();
    let mut app = TrayApp {
        controller,
        draft,
        backend,
        hotkeys,
        hotkey_events,
        instance,
        foreground: ForegroundTracker::new(),
        exe,
        tsf_admin,
        tsf_state,
        tray: None,
        menu_ids: MenuIds::default(),
        window_visible: false,
        shutdown: false,
        error: None,
        status: None,
    };

    let initial = app.controller.config().clone();
    match apply_services_with_diagnostic(&mut app.hotkeys, &mut app.backend, &initial) {
        Ok(Some(diagnostic)) => app.error = Some(diagnostic),
        Ok(None) => {}
        Err(err) => app.error = Some(err),
    }
    if let Some(notice) = app.backend.take_notice() {
        app.status = Some(notice);
    }

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("S-EV Settings")
            .with_inner_size([560.0, 560.0])
            .with_min_inner_size([420.0, 420.0])
            .with_visible(false),
        ..Default::default()
    };
    let app_result = eframe::run_native(
        "S-EV",
        options,
        Box::new(move |_creation| {
            let (tray, ids) =
                create_tray().map_err(|err| -> Box<dyn std::error::Error + Send + Sync> {
                    Box::new(std::io::Error::other(err))
                })?;
            app.tray = Some(tray);
            app.menu_ids = ids;
            let config = app.controller.config().clone();
            app.update_tooltip(&config);
            Ok(Box::new(app))
        }),
    );
    app_result.map_err(|err| err.to_string())
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::path::{Path, PathBuf};
    use std::rc::Rc;

    use sev_config::{Backend, Config};
    use sev_hook::ElevationError;

    use super::{
        apply_services, apply_services_with_diagnostic, open_keyboard_settings_action,
        restart_elevated_with_services, tooltip_text,
    };
    use crate::backend::{BackendError, BackendManager, BackendOps, TSF_NOT_ENABLED_ACTION};
    use crate::settings::{Hotkey, HotkeyApi, HotkeyController, HotkeyError};
    use crate::single_instance::{AlreadyRunning, InstanceBackend, RestartOutcome, SingleInstance};

    struct FakeHotkeyApi {
        calls: Rc<RefCell<Vec<String>>>,
        registered: Rc<Cell<bool>>,
        conflict: Option<String>,
    }

    impl FakeHotkeyApi {
        #[allow(clippy::type_complexity)]
        fn new(conflict: Option<&str>) -> (Self, Rc<RefCell<Vec<String>>>, Rc<Cell<bool>>) {
            let calls = Rc::new(RefCell::new(Vec::new()));
            let registered = Rc::new(Cell::new(false));
            (
                Self {
                    calls: Rc::clone(&calls),
                    registered: Rc::clone(&registered),
                    conflict: conflict.map(str::to_owned),
                },
                calls,
                registered,
            )
        }
    }

    impl HotkeyApi for FakeHotkeyApi {
        fn register(&mut self, hotkey: &Hotkey) -> Result<(), HotkeyError> {
            self.calls
                .borrow_mut()
                .push(format!("register:{}", hotkey.label));
            if self.conflict.as_deref() == Some(hotkey.label.as_str()) {
                Err(HotkeyError::AlreadyRegistered)
            } else {
                self.registered.set(true);
                Ok(())
            }
        }

        fn unregister(&mut self) {
            self.calls.borrow_mut().push("unregister".to_owned());
            self.registered.set(false);
        }
    }

    struct FakeOps {
        events: Rc<RefCell<Vec<String>>>,
        active: Rc<RefCell<Option<Backend>>>,
        tip_enabled: bool,
    }

    impl FakeOps {
        #[allow(clippy::type_complexity)]
        fn new() -> (Self, Rc<RefCell<Vec<String>>>, Rc<RefCell<Option<Backend>>>) {
            let events = Rc::new(RefCell::new(Vec::new()));
            let active = Rc::new(RefCell::new(None));
            (
                Self {
                    events: Rc::clone(&events),
                    active: Rc::clone(&active),
                    tip_enabled: true,
                },
                events,
                active,
            )
        }
    }

    impl BackendOps for FakeOps {
        fn start_hook(&mut self, _config: &Config) -> Result<(), BackendError> {
            assert!(self.active.borrow().is_none(), "backend overlap");
            *self.active.borrow_mut() = Some(Backend::Hook);
            self.events.borrow_mut().push("start_hook".to_owned());
            Ok(())
        }

        fn stop_hook(&mut self) -> Result<(), BackendError> {
            assert_eq!(*self.active.borrow(), Some(Backend::Hook));
            *self.active.borrow_mut() = None;
            self.events.borrow_mut().push("stop_hook".to_owned());
            Ok(())
        }

        fn start_tsf(&mut self, _config: &Config) -> Result<(), BackendError> {
            assert!(self.active.borrow().is_none(), "backend overlap");
            *self.active.borrow_mut() = Some(Backend::Tsf);
            self.events.borrow_mut().push("start_tsf".to_owned());
            Ok(())
        }

        fn stop_tsf(&mut self) -> Result<(), BackendError> {
            assert_eq!(*self.active.borrow(), Some(Backend::Tsf));
            *self.active.borrow_mut() = None;
            self.events.borrow_mut().push("stop_tsf".to_owned());
            Ok(())
        }

        fn tip_enabled(&mut self) -> bool {
            self.tip_enabled
        }

        fn open_keyboard_settings(&mut self) -> Result<(), BackendError> {
            self.events
                .borrow_mut()
                .push("open_keyboard_settings".to_owned());
            Ok(())
        }
    }

    #[derive(Clone, Default)]
    struct LockShared {
        held: Rc<Cell<bool>>,
        fail_acquire: Rc<Cell<bool>>,
        calls: Rc<Cell<usize>>,
    }

    struct FakeLock {
        shared: LockShared,
    }

    impl InstanceBackend for FakeLock {
        fn try_acquire(&mut self) -> Result<(), AlreadyRunning> {
            self.shared.calls.set(self.shared.calls.get() + 1);
            if self.shared.fail_acquire.get() || self.shared.held.get() {
                return Err(AlreadyRunning);
            }
            self.shared.held.set(true);
            Ok(())
        }

        fn release(&mut self) {
            assert!(self.shared.held.get(), "releasing unheld guard");
            self.shared.held.set(false);
        }
    }

    fn hook_config() -> Config {
        Config {
            enabled: true,
            backend: Backend::Hook,
            toggle_hotkey: Some("Ctrl+Shift+V".into()),
            ..Config::default()
        }
    }

    fn exe() -> PathBuf {
        std::env::temp_dir().join("sev-tray.exe")
    }

    struct Fixture {
        hotkeys: HotkeyController<FakeHotkeyApi>,
        backend: BackendManager<FakeOps>,
        calls: Rc<RefCell<Vec<String>>>,
        registered: Rc<Cell<bool>>,
        events: Rc<RefCell<Vec<String>>>,
        active: Rc<RefCell<Option<Backend>>>,
        shared: LockShared,
    }

    fn fixture(config: &Config) -> Fixture {
        let (hotkey_api, calls, registered) = FakeHotkeyApi::new(None);
        let (ops, events, active) = FakeOps::new();
        let mut hotkeys = HotkeyController::new(hotkey_api);
        let mut backend = BackendManager::new(ops);
        apply_services(&mut hotkeys, &mut backend, config).unwrap();
        Fixture {
            hotkeys,
            backend,
            calls,
            registered,
            events,
            active,
            shared: LockShared::default(),
        }
    }

    #[test]
    fn invalid_saved_hotkey_is_treated_as_unset_and_backend_still_starts() {
        let (hotkey_api, calls, registered) = FakeHotkeyApi::new(None);
        let (ops, events, active) = FakeOps::new();
        let mut hotkeys = HotkeyController::new(hotkey_api);
        let mut backend = BackendManager::new(ops);
        let config = Config {
            backend: Backend::Hook,
            toggle_hotkey: Some("Ctrl+Ctrl+V".into()),
            ..Default::default()
        };
        let diagnostic = apply_services_with_diagnostic(&mut hotkeys, &mut backend, &config)
            .unwrap()
            .expect("invalid saved hotkey must surface a diagnostic");
        assert!(diagnostic.contains("invalid"));
        assert!(diagnostic.contains("Ctrl+Ctrl+V"));
        assert!(!registered.get());
        assert!(calls.borrow().is_empty());
        assert_eq!(hotkeys.current(), None);
        assert_eq!(*active.borrow(), Some(Backend::Hook));
        assert_eq!(events.borrow().as_slice(), ["start_hook"]);
    }

    #[test]
    fn startup_tsf_notice_surfaces_in_tooltip_without_error() {
        let config = Config {
            backend: Backend::Tsf,
            ..Default::default()
        };
        let tooltip = tooltip_text(&config, None, Some(TSF_NOT_ENABLED_ACTION));
        assert!(tooltip.contains("TSF mode selected"));
        assert!(tooltip.contains("S-EV"));
        assert!(tooltip_text(&config, Some("boom"), Some(TSF_NOT_ENABLED_ACTION)).contains("boom"));
    }

    #[test]
    fn open_keyboard_settings_action_uses_backend_and_updates_status() {
        let (ops, events, _) = FakeOps::new();
        let mut backend = BackendManager::new(ops);
        let mut error = Some("old error".to_owned());
        let mut status = None;
        open_keyboard_settings_action(&mut backend, &mut error, &mut status);
        assert!(error.is_none());
        assert!(
            status
                .as_deref()
                .is_some_and(|text| text.contains("keyboard settings"))
        );
        assert_eq!(events.borrow().as_slice(), ["open_keyboard_settings"]);
    }

    #[test]
    fn apply_services_hotkey_failure_never_starts_selected_backend() {
        let (hotkey_api, calls, _) = FakeHotkeyApi::new(Some("Alt+F8"));
        let (ops, events, active) = FakeOps::new();
        let mut hotkeys = HotkeyController::new(hotkey_api);
        let mut backend = BackendManager::new(ops);
        let config = Config {
            backend: Backend::Hook,
            toggle_hotkey: Some("Alt+F8".into()),
            ..Config::default()
        };
        let error = apply_services(&mut hotkeys, &mut backend, &config).unwrap_err();
        assert!(error.contains("already registered"));
        assert!(events.borrow().is_empty(), "backend must not start");
        assert!(active.borrow().is_none());
        assert_eq!(calls.borrow().as_slice(), ["register:Alt+F8"]);
    }

    #[test]
    fn elevated_restart_unregisters_hotkey_and_stops_backend_before_launch_then_restores_on_cancel()
    {
        let config = hook_config();
        let mut fixture = fixture(&config);
        let mut instance = SingleInstance::new(FakeLock {
            shared: fixture.shared.clone(),
        });
        instance.acquire().ok();
        let launch_calls = Rc::clone(&fixture.calls);
        let launch_registered = Rc::clone(&fixture.registered);
        let launch_events = Rc::clone(&fixture.events);
        let launch_active = Rc::clone(&fixture.active);
        let launch_shared = fixture.shared.clone();
        let exe = exe();
        let outcome = restart_elevated_with_services(
            &mut instance,
            &mut fixture.hotkeys,
            &mut fixture.backend,
            &config,
            &exe,
            move |_path| {
                assert!(!launch_shared.held.get(), "guard released before runas");
                assert!(!launch_registered.get(), "hotkey unregistered before runas");
                assert!(
                    launch_active.borrow().is_none(),
                    "backend stopped before runas"
                );
                assert_eq!(
                    launch_calls.borrow().last().map(String::as_str),
                    Some("unregister")
                );
                assert_eq!(
                    launch_events.borrow().last().map(String::as_str),
                    Some("stop_hook")
                );
                Err(ElevationError::Cancelled)
            },
        );
        match outcome {
            RestartOutcome::StayedAlive { message } => assert!(message.contains("cancelled")),
            other => panic!("unexpected outcome: {other:?}"),
        }
        assert!(instance.is_held());
        assert!(
            fixture.registered.get(),
            "hotkey restored after cancellation"
        );
        assert_eq!(fixture.hotkeys.current().unwrap().label, "Ctrl+Shift+V");
        assert_eq!(*fixture.active.borrow(), Some(Backend::Hook));
        assert_eq!(
            fixture.calls.borrow().as_slice(),
            [
                "register:Ctrl+Shift+V",
                "unregister",
                "register:Ctrl+Shift+V"
            ]
        );
        assert_eq!(
            fixture.events.borrow().as_slice(),
            ["start_hook", "stop_hook", "start_hook"]
        );
    }

    #[test]
    fn elevated_restart_launched_leaves_hotkey_and_backend_free_for_elevated_tray() {
        let config = hook_config();
        let mut fixture = fixture(&config);
        let shared = fixture.shared.clone();
        let registered = Rc::clone(&fixture.registered);
        let active = Rc::clone(&fixture.active);
        let calls = Rc::clone(&fixture.calls);
        let events = Rc::clone(&fixture.events);
        let mut instance = SingleInstance::new(FakeLock {
            shared: fixture.shared.clone(),
        });
        instance.acquire().ok();
        let outcome = restart_elevated_with_services(
            &mut instance,
            &mut fixture.hotkeys,
            &mut fixture.backend,
            &config,
            &exe(),
            move |_path| {
                assert!(!shared.held.get());
                assert!(!registered.get());
                assert!(active.borrow().is_none());
                Ok(())
            },
        );
        assert_eq!(outcome, RestartOutcome::Launched);
        assert!(!instance.is_held());
        assert!(!fixture.registered.get());
        assert!(fixture.hotkeys.current().is_none());
        assert!(fixture.active.borrow().is_none());
        assert_eq!(
            calls.borrow().as_slice(),
            ["register:Ctrl+Shift+V", "unregister"],
            "ordinary tray must not re-register its hotkey before exiting"
        );
        assert_eq!(events.borrow().as_slice(), ["start_hook", "stop_hook"]);
    }

    #[test]
    fn elevated_restart_refused_when_saved_backend_is_tsf_without_pausing_services() {
        let config = Config {
            backend: Backend::Tsf,
            toggle_hotkey: Some("Ctrl+Shift+V".into()),
            ..Config::default()
        };
        let mut fixture = fixture(&config);
        let launched = Rc::new(Cell::new(false));
        let launched_flag = Rc::clone(&launched);
        let mut instance = SingleInstance::new(FakeLock {
            shared: fixture.shared.clone(),
        });
        let _ = instance.acquire();
        let outcome = restart_elevated_with_services(
            &mut instance,
            &mut fixture.hotkeys,
            &mut fixture.backend,
            &config,
            &exe(),
            move |_| {
                launched_flag.set(true);
                Ok(())
            },
        );
        match outcome {
            RestartOutcome::Failed { message } => {
                assert!(message.contains("saved backend is Hook"))
            }
            other => panic!("unexpected outcome: {other:?}"),
        }
        assert!(!launched.get());
        assert!(fixture.registered.get());
        assert_eq!(*fixture.active.borrow(), Some(Backend::Tsf));
        assert_eq!(
            fixture.events.borrow().as_slice(),
            ["start_tsf"],
            "services must not be paused when restart is refused"
        );
    }

    #[test]
    fn elevated_restart_refused_without_guard_and_does_not_touch_services() {
        let config = hook_config();
        let mut fixture = fixture(&config);
        let launched = Rc::new(Cell::new(false));
        let launched_flag = Rc::clone(&launched);
        let shared = fixture.shared.clone();
        // Simulate losing the guard (for example another instance took over).
        shared.held.set(false);
        let mut instance = SingleInstance::new(FakeLock { shared });
        let outcome = restart_elevated_with_services(
            &mut instance,
            &mut fixture.hotkeys,
            &mut fixture.backend,
            &config,
            &exe(),
            move |_| {
                launched_flag.set(true);
                Ok(())
            },
        );
        match outcome {
            RestartOutcome::Failed { message } => {
                assert!(message.contains("single-instance guard"))
            }
            other => panic!("unexpected outcome: {other:?}"),
        }
        assert!(!launched.get());
        assert!(fixture.registered.get());
        assert_eq!(*fixture.active.borrow(), Some(Backend::Hook));
        assert_eq!(fixture.events.borrow().as_slice(), ["start_hook"]);
        assert_eq!(fixture.calls.borrow().as_slice(), ["register:Ctrl+Shift+V"]);
    }

    #[test]
    fn elevated_restart_reacquire_failure_keeps_services_paused_and_marks_exit() {
        let config = hook_config();
        let mut fixture = fixture(&config);
        let shared = fixture.shared.clone();
        let mut instance = SingleInstance::new(FakeLock {
            shared: shared.clone(),
        });
        let _ = instance.acquire();
        let launch_shared = shared.clone();
        let outcome = restart_elevated_with_services(
            &mut instance,
            &mut fixture.hotkeys,
            &mut fixture.backend,
            &config,
            &exe(),
            move |_| {
                launch_shared.fail_acquire.set(true);
                Err(ElevationError::Cancelled)
            },
        );
        match outcome {
            RestartOutcome::Failed { message } => {
                assert!(message.contains("cancelled"));
                assert!(message.contains("exit to avoid a duplicate"));
            }
            other => panic!("unexpected outcome: {other:?}"),
        }
        assert!(!instance.is_held());
        assert!(!fixture.registered.get());
        assert!(fixture.hotkeys.current().is_none());
        assert!(fixture.active.borrow().is_none());
        assert_eq!(
            fixture.calls.borrow().as_slice(),
            ["register:Ctrl+Shift+V", "unregister"]
        );
        assert_eq!(
            fixture.events.borrow().as_slice(),
            ["start_hook", "stop_hook"]
        );
    }

    #[test]
    fn elevated_restart_invalid_exe_keeps_services_running() {
        let config = hook_config();
        let mut fixture = fixture(&config);
        let shared = fixture.shared.clone();
        let mut instance = SingleInstance::new(FakeLock { shared });
        let _ = instance.acquire();
        let launched = Rc::new(Cell::new(false));
        let launched_flag = Rc::clone(&launched);
        let outcome = restart_elevated_with_services(
            &mut instance,
            &mut fixture.hotkeys,
            &mut fixture.backend,
            &config,
            Path::new("notepad.exe"),
            move |_| {
                launched_flag.set(true);
                Ok(())
            },
        );
        assert!(matches!(outcome, RestartOutcome::Failed { .. }));
        assert!(!launched.get());
        assert!(instance.is_held());
        assert!(fixture.registered.get());
        assert_eq!(*fixture.active.borrow(), Some(Backend::Hook));
        assert_eq!(fixture.events.borrow().as_slice(), ["start_hook"]);
        assert_eq!(fixture.calls.borrow().as_slice(), ["register:Ctrl+Shift+V"]);
    }
}
