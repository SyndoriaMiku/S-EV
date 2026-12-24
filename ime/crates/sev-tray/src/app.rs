//! Tray icon, settings window, and runtime wiring.

use std::path::PathBuf;
use std::time::Duration;

use eframe::egui;
use sev_config::{Backend, Config};
use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::backend::{BackendManager, SystemOps};
use crate::settings::{
    HotkeyController, SettingsController, SettingsDraft, SystemHotkeyApi, foreground_app_name,
    resolve_config_path,
};
use crate::single_instance::{RestartOutcome, TrayInstance, WindowsInstanceBackend};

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

fn apply_services(
    hotkeys: &mut HotkeyController<SystemHotkeyApi>,
    backend: &mut BackendManager<SystemOps>,
    config: &Config,
) -> Result<(), String> {
    let hotkey_result = hotkeys.apply(config.toggle_hotkey.as_deref());
    let backend_result = backend.apply(config);
    match (hotkey_result, backend_result) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(hotkey), Ok(())) => Err(hotkey.to_string()),
        (Ok(()), Err(backend)) => Err(backend.to_string()),
        (Err(hotkey), Err(backend)) => Err(format!("{hotkey}; {backend}")),
    }
}

struct TrayApp {
    controller: SettingsController,
    draft: SettingsDraft,
    backend: BackendManager<SystemOps>,
    hotkeys: HotkeyController<SystemHotkeyApi>,
    hotkey_events: std::sync::mpsc::Receiver<()>,
    instance: TrayInstance,
    exe: PathBuf,
    tray: Option<TrayIcon>,
    menu_ids: MenuIds,
    window_visible: bool,
    shutdown: bool,
    error: Option<String>,
    status: Option<String>,
}

impl TrayApp {
    fn service_status(&self, config: &Config) -> String {
        let backend = match config.backend {
            Backend::Hook => "Hook",
            Backend::Tsf => "TSF",
        };
        let state = if config.enabled { "on" } else { "off" };
        format!("S-EV IME ({backend}, {state})")
    }

    fn update_tooltip(&mut self, config: &Config) {
        if let Some(tray) = &self.tray {
            let _ = tray.set_tooltip(Some(self.service_status(config)));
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
        if let Some(config) = self.commit(&next) {
            self.update_tooltip(&config);
        }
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
        if let Some(config) = outcome {
            self.update_tooltip(&config);
        }
    }

    fn request_restart_elevated(&mut self, ctx: &egui::Context) {
        let exe = self.exe.clone();
        let current = self.controller.config().clone();
        let mut paused = current.clone();
        paused.enabled = false;
        // Stop this process's hook and hotkey before `runas` so the elevated tray can acquire
        // both without overlapping the ordinary tray.
        if let Err(err) = apply_services(&mut self.hotkeys, &mut self.backend, &paused) {
            self.error = Some(format!("could not prepare elevated restart: {err}"));
            return;
        }
        match self
            .instance
            .restart_elevated(&exe, sev_hook::relaunch_elevated)
        {
            RestartOutcome::Launched => {
                self.shutdown = true;
                self.status = Some("Restarting with Administrator privileges...".to_owned());
                self.error = None;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            RestartOutcome::StayedAlive { message } | RestartOutcome::Failed { message } => {
                let mut error = message;
                if self.instance.is_held() {
                    // UAC was cancelled or the launch failed: restore this still-running tray.
                    if let Err(err) = apply_services(&mut self.hotkeys, &mut self.backend, &current)
                    {
                        error = format!("{error} Could not restore input backend: {err}");
                    }
                } else {
                    error = format!(
                        "{error} Input backend remains stopped because this process no longer owns the single-instance guard."
                    );
                }
                self.error = Some(error);
            }
        }
    }

    fn show_settings(&mut self, ctx: &egui::Context) {
        self.window_visible = true;
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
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
        {
            let Self {
                controller,
                draft,
                backend,
                hotkeys,
                error,
                status,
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
                    match foreground_app_name() {
                        Some(name) => match draft.add_foreground_exclusion(&name) {
                            Ok(()) => *error = None,
                            Err(err) => *error = Some(err.to_string()),
                        },
                        None => *error = Some("Could not read the foreground app name.".to_owned()),
                    }
                }

                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("Save settings").clicked() {
                        save = true;
                    }
                });
                if draft.restart_elevated_available() {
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
    }
}

impl eframe::App for TrayApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.handle_tray_events(ctx);
        self.handle_hotkey_events();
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
    if instance.acquire().is_err() {
        return Ok(());
    }

    let (controller, draft, _diagnostic) = SettingsController::open(config_path);
    let (hotkey_api, hotkey_events) = SystemHotkeyApi::new();
    let hotkeys = HotkeyController::new(hotkey_api);
    let backend = BackendManager::new(SystemOps::new());
    let mut app = TrayApp {
        controller,
        draft,
        backend,
        hotkeys,
        hotkey_events,
        instance,
        exe,
        tray: None,
        menu_ids: MenuIds::default(),
        window_visible: false,
        shutdown: false,
        error: None,
        status: None,
    };

    let initial = app.controller.config().clone();
    if let Err(err) = {
        let hotkeys = &mut app.hotkeys;
        let backend = &mut app.backend;
        apply_services(hotkeys, backend, &initial)
    } {
        app.error = Some(err);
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
