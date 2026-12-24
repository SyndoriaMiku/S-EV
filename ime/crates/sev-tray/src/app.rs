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

const BG: egui::Color32 = egui::Color32::from_rgb(18, 20, 19);
const HEADER_BG: egui::Color32 = egui::Color32::from_rgb(22, 25, 23);
const SIDEBAR_BG: egui::Color32 = egui::Color32::from_rgb(18, 20, 19);
const CONTENT_BG: egui::Color32 = egui::Color32::from_rgb(22, 25, 23);
const SURFACE: egui::Color32 = egui::Color32::from_rgb(29, 33, 31);
const SURFACE_HOVER: egui::Color32 = egui::Color32::from_rgb(37, 42, 39);
const INPUT_BG: egui::Color32 = egui::Color32::from_rgb(15, 17, 16);
const BORDER: egui::Color32 = egui::Color32::from_rgb(47, 53, 49);
const TEXT: egui::Color32 = egui::Color32::from_rgb(236, 233, 223);
const MUTED: egui::Color32 = egui::Color32::from_rgb(154, 159, 149);
const ACCENT: egui::Color32 = egui::Color32::from_rgb(224, 118, 86);
const ON_ACCENT: egui::Color32 = egui::Color32::from_rgb(24, 17, 14);
const SUCCESS: egui::Color32 = egui::Color32::from_rgb(137, 181, 140);
const WARNING: egui::Color32 = egui::Color32::from_rgb(221, 177, 99);
const DANGER: egui::Color32 = egui::Color32::from_rgb(226, 117, 108);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum SettingsSection {
    #[default]
    Overview,
    Hotkeys,
    Apps,
    System,
    About,
}

impl SettingsSection {
    fn label(self) -> &'static str {
        match self {
            Self::Overview => "Gõ tiếng Việt",
            Self::Hotkeys => "Phím tắt",
            Self::Apps => "Ứng dụng",
            Self::System => "Hệ thống",
            Self::About => "Thông tin",
        }
    }
}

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

fn custom_family(name: &str) -> egui::FontFamily {
    egui::FontFamily::Name(name.into())
}

fn display_font(size: f32) -> egui::FontId {
    egui::FontId::new(size, custom_family("sev-display"))
}

fn strong_font(size: f32) -> egui::FontId {
    egui::FontId::new(size, custom_family("sev-strong"))
}

fn setup_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let base_fallback = fonts
        .families
        .get(&egui::FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    let mut proportional = base_fallback.clone();
    let mut loaded_ui = false;
    if let Ok(bytes) = std::fs::read(r"C:\Windows\Fonts\segoeui.ttf") {
        fonts.font_data.insert(
            "sev-ui".to_owned(),
            std::sync::Arc::new(egui::FontData::from_owned(bytes)),
        );
        proportional.insert(0, "sev-ui".to_owned());
        loaded_ui = true;
    }
    let mut strong = proportional.clone();
    if let Ok(bytes) = std::fs::read(r"C:\Windows\Fonts\seguisb.ttf") {
        fonts.font_data.insert(
            "sev-strong".to_owned(),
            std::sync::Arc::new(egui::FontData::from_owned(bytes)),
        );
        strong.insert(0, "sev-strong".to_owned());
    }
    let mut display = proportional.clone();
    if let Ok(bytes) = std::fs::read(r"C:\Windows\Fonts\bahnschrift.ttf") {
        fonts.font_data.insert(
            "sev-display".to_owned(),
            std::sync::Arc::new(egui::FontData::from_owned(bytes)),
        );
        display.insert(0, "sev-display".to_owned());
    }
    let mut monospace = fonts
        .families
        .get(&egui::FontFamily::Monospace)
        .cloned()
        .unwrap_or_default();
    if loaded_ui {
        monospace.push("sev-ui".to_owned());
    }
    fonts
        .families
        .insert(egui::FontFamily::Proportional, proportional);
    fonts
        .families
        .insert(egui::FontFamily::Monospace, monospace);
    fonts.families.insert(custom_family("sev-strong"), strong);
    fonts.families.insert(custom_family("sev-display"), display);
    ctx.set_fonts(fonts);
}

fn setup_style(ctx: &egui::Context) {
    ctx.set_theme(egui::ThemePreference::Dark);
    let mut style = (*ctx.style_of(egui::Theme::Dark)).clone();
    style.visuals = egui::Visuals::dark();
    style.visuals.override_text_color = Some(TEXT);
    style.visuals.panel_fill = BG;
    style.visuals.window_fill = BG;
    style.visuals.extreme_bg_color = INPUT_BG;
    style.visuals.text_edit_bg_color = Some(INPUT_BG);
    style.visuals.window_stroke = egui::Stroke::new(1.0, BORDER);
    style.visuals.selection.bg_fill = egui::Color32::from_rgba_unmultiplied(224, 118, 86, 80);
    style.visuals.selection.stroke = egui::Stroke::new(1.0, ACCENT);
    style.visuals.widgets.noninteractive.bg_fill = SURFACE;
    style.visuals.widgets.noninteractive.bg_stroke = egui::Stroke::NONE;
    style.visuals.widgets.noninteractive.fg_stroke = egui::Stroke::new(1.0, TEXT);
    style.visuals.widgets.inactive.bg_fill = SURFACE;
    style.visuals.widgets.inactive.weak_bg_fill = SURFACE;
    style.visuals.widgets.inactive.bg_stroke = egui::Stroke::NONE;
    style.visuals.widgets.inactive.fg_stroke = egui::Stroke::new(1.0, TEXT);
    style.visuals.widgets.inactive.corner_radius = egui::CornerRadius::same(7);
    style.visuals.widgets.hovered.bg_fill = SURFACE_HOVER;
    style.visuals.widgets.hovered.weak_bg_fill = SURFACE_HOVER;
    style.visuals.widgets.hovered.bg_stroke = egui::Stroke::NONE;
    style.visuals.widgets.hovered.fg_stroke = egui::Stroke::new(1.0, TEXT);
    style.visuals.widgets.hovered.corner_radius = egui::CornerRadius::same(7);
    style.visuals.widgets.active.bg_fill = SURFACE_HOVER;
    style.visuals.widgets.active.weak_bg_fill = SURFACE_HOVER;
    style.visuals.widgets.active.bg_stroke = egui::Stroke::NONE;
    style.visuals.widgets.active.fg_stroke = egui::Stroke::new(1.0, TEXT);
    style.spacing.item_spacing = egui::vec2(8.0, 8.0);
    style.spacing.button_padding = egui::vec2(12.0, 7.0);
    style.spacing.interact_size = egui::vec2(36.0, 28.0);
    style
        .text_styles
        .insert(egui::TextStyle::Body, egui::FontId::proportional(14.0));
    ctx.set_style_of(egui::Theme::Dark, style);
}

fn surface<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    egui::Frame::new()
        .fill(SURFACE)
        .corner_radius(10.0)
        .inner_margin(egui::Margin::symmetric(18, 16))
        .show(ui, add)
        .inner
}

fn section_heading(ui: &mut egui::Ui, title: &str, subtitle: &str) {
    ui.label(
        egui::RichText::new(title)
            .font(display_font(27.0))
            .color(TEXT),
    );
    ui.add_space(2.0);
    ui.label(egui::RichText::new(subtitle).size(13.0).color(MUTED));
    ui.add_space(14.0);
}

fn group_title(ui: &mut egui::Ui, title: &str) {
    ui.label(
        egui::RichText::new(title)
            .font(strong_font(14.5))
            .color(TEXT),
    );
    ui.add_space(2.0);
}

fn muted_note(ui: &mut egui::Ui, text: &str) {
    ui.label(egui::RichText::new(text).size(12.5).color(MUTED));
}

fn primary_button(text: impl Into<String>) -> egui::Button<'static> {
    egui::Button::new(
        egui::RichText::new(text.into())
            .font(strong_font(13.5))
            .color(ON_ACCENT),
    )
    .fill(ACCENT)
    .stroke(egui::Stroke::NONE)
    .corner_radius(7.0)
}

fn secondary_button(text: impl Into<String>) -> egui::Button<'static> {
    egui::Button::new(
        egui::RichText::new(text.into())
            .font(strong_font(13.0))
            .color(TEXT),
    )
    .fill(SURFACE)
    .stroke(egui::Stroke::NONE)
    .corner_radius(7.0)
}

fn text_button(text: impl Into<String>, color: egui::Color32) -> egui::Button<'static> {
    egui::Button::new(egui::RichText::new(text.into()).size(12.5).color(color))
        .frame(false)
        .corner_radius(5.0)
}

fn segment_button(ui: &mut egui::Ui, text: &str, selected: bool, width: f32) -> egui::Response {
    let button = egui::Button::new(
        egui::RichText::new(text)
            .font(strong_font(13.0))
            .color(if selected { ON_ACCENT } else { MUTED }),
    )
    .fill(if selected { ACCENT } else { INPUT_BG })
    .stroke(egui::Stroke::NONE)
    .corner_radius(7.0)
    .min_size(egui::vec2(width, 30.0));
    ui.add(button)
}

fn toggle_switch(ui: &mut egui::Ui, on: &mut bool) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(40.0, 22.0), egui::Sense::click());
    let mut response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    let painter = ui.painter();
    painter.rect_filled(
        rect,
        egui::CornerRadius::same(11),
        if *on { ACCENT } else { INPUT_BG },
    );
    let knob_x = if *on {
        rect.right() - 11.0
    } else {
        rect.left() + 11.0
    };
    painter.circle_filled(
        egui::pos2(knob_x, rect.center().y),
        7.5,
        if *on { ON_ACCENT } else { MUTED },
    );
    response
}

fn toggle_row(ui: &mut egui::Ui, title: &str, detail: &str, on: &mut bool) {
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.label(
                egui::RichText::new(title)
                    .font(strong_font(14.5))
                    .color(TEXT),
            );
            ui.label(egui::RichText::new(detail).size(12.5).color(MUTED));
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            toggle_switch(ui, on);
        });
    });
}

fn status_dot(ui: &mut egui::Ui, color: egui::Color32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(9.0, 9.0), egui::Sense::hover());
    ui.painter().circle_filled(rect.center(), 3.5, color);
}

fn key_value_row(ui: &mut egui::Ui, label: &str, value: &str) {
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(label).size(13.0).color(MUTED));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(
                egui::RichText::new(value)
                    .font(strong_font(13.0))
                    .color(TEXT),
            );
        });
    });
}

fn notice(ui: &mut egui::Ui, text: &str, color: egui::Color32) {
    egui::Frame::new()
        .fill(SURFACE)
        .corner_radius(8.0)
        .inner_margin(egui::Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(text).size(12.5).color(color));
        });
    ui.add_space(6.0);
}

fn header_field(ui: &mut egui::Ui, label: &str, add: impl FnOnce(&mut egui::Ui)) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 5.0;
        ui.label(egui::RichText::new(label).size(11.5).color(MUTED));
        add(ui);
    });
}

fn fixed_field(ui: &mut egui::Ui, text: &str, width: f32) {
    ui.allocate_ui_with_layout(
        egui::vec2(width, 30.0),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.label(
                egui::RichText::new(text)
                    .font(strong_font(13.5))
                    .color(TEXT),
            );
        },
    );
}

fn sidebar_item(ui: &mut egui::Ui, selected: bool, label: &str) -> bool {
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 38.0), egui::Sense::click());
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    let painter = ui.painter();
    if selected {
        painter.rect_filled(rect, egui::CornerRadius::same(7), SURFACE);
    } else if response.hovered() {
        painter.rect_filled(rect, egui::CornerRadius::same(7), SURFACE_HOVER);
    }
    painter.text(
        egui::pos2(rect.left() + 14.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        strong_font(14.0),
        if selected { ACCENT } else { MUTED },
    );
    response.clicked()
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
    window_sized: bool,
    hide_frames: u8,
    section: SettingsSection,
    evkey_path: Option<PathBuf>,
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

    fn apply_window_size(&mut self, ctx: &egui::Context) {
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(920.0, 700.0)));
        if let Some(monitor) = ctx.input(|input| input.viewport().monitor_size) {
            let outer = egui::vec2(920.0 + 16.0, 700.0 + 39.0);
            let position = egui::pos2(
                ((monitor.x - outer.x) * 0.5).max(0.0),
                ((monitor.y - outer.y) * 0.5).max(0.0),
            );
            ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(position));
        }
        self.window_sized = true;
    }

    fn ensure_window_size(&mut self, ctx: &egui::Context, actual: Option<egui::Vec2>) {
        let wrong_size =
            actual.is_some_and(|size| (size.x - 920.0).abs() > 1.0 || (size.y - 700.0).abs() > 1.0);
        if !self.window_sized || wrong_size {
            self.apply_window_size(ctx);
        }
    }

    fn show_settings(&mut self, ctx: &egui::Context) {
        self.tsf_state = self.tsf_admin.state();
        self.hide_frames = 0;
        self.apply_window_size(ctx);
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
                section,
                evkey_path,
                ..
            } = self;

            egui::Panel::top("sev_header")
                .frame(
                    egui::Frame::new()
                        .fill(HEADER_BG)
                        .inner_margin(egui::Margin::symmetric(22, 14)),
                )
                .show(root_ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("S-EV")
                                .font(display_font(23.0))
                                .color(TEXT),
                        );
                        ui.add_space(2.0);
                        ui.label(
                            egui::RichText::new("Bộ gõ Tiếng Việt")
                                .size(13.0)
                                .color(MUTED),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(
                                egui::RichText::new(format!("v{}", env!("CARGO_PKG_VERSION")))
                                    .size(11.5)
                                    .color(MUTED),
                            );
                        });
                    });
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        header_field(ui, "Bật / Tắt", |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 4.0;
                                if segment_button(ui, "Tắt", !draft.enabled, 52.0).clicked() {
                                    draft.enabled = false;
                                }
                                if segment_button(ui, "Bật", draft.enabled, 52.0).clicked() {
                                    draft.enabled = true;
                                }
                            });
                        });
                        ui.add_space(24.0);
                        header_field(ui, "Bảng mã", |ui| fixed_field(ui, "Unicode", 86.0));
                        ui.add_space(24.0);
                        header_field(ui, "Kiểu gõ", |ui| fixed_field(ui, "Telex", 58.0));
                        ui.add_space(24.0);
                        header_field(ui, "Cơ chế", |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 4.0;
                                if segment_button(ui, "Hook", draft.backend == Backend::Hook, 62.0)
                                    .clicked()
                                {
                                    draft.backend = Backend::Hook;
                                }
                                if segment_button(ui, "TSF", draft.backend == Backend::Tsf, 54.0)
                                    .clicked()
                                {
                                    draft.backend = Backend::Tsf;
                                }
                            });
                        });
                    });
                });

            egui::Panel::bottom("sev_footer")
                .frame(
                    egui::Frame::new()
                        .fill(HEADER_BG)
                        .inner_margin(egui::Margin::symmetric(22, 10)),
                )
                .show(root_ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(format!(
                                "Cấu hình: {}",
                                controller.path().display()
                            ))
                            .size(11.5)
                            .color(MUTED),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add_sized([132.0, 34.0], primary_button("Lưu cài đặt"))
                                .clicked()
                            {
                                save = true;
                            }
                        });
                    });
                });

            egui::Panel::left("sev_sidebar")
                .exact_size(184.0)
                .resizable(false)
                .frame(
                    egui::Frame::new()
                        .fill(SIDEBAR_BG)
                        .inner_margin(egui::Margin::symmetric(14, 18)),
                )
                .show(root_ui, |ui| {
                    for item in [
                        SettingsSection::Overview,
                        SettingsSection::Hotkeys,
                        SettingsSection::Apps,
                        SettingsSection::System,
                        SettingsSection::About,
                    ] {
                        if sidebar_item(ui, *section == item, item.label()) {
                            *section = item;
                        }
                        ui.add_space(3.0);
                    }
                });

            egui::CentralPanel::default()
                .frame(
                    egui::Frame::new()
                        .fill(CONTENT_BG)
                        .inner_margin(egui::Margin::symmetric(28, 24)),
                )
                .show(root_ui, |ui| {
                    if let Some(diagnostic) = controller.diagnostic() {
                        notice(ui, diagnostic, WARNING);
                    }
                    if let Some(message) = error.as_ref() {
                        notice(ui, message, DANGER);
                    }
                    if let Some(message) = status.as_ref() {
                        notice(ui, message, SUCCESS);
                    }
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| match *section {
                            SettingsSection::Overview => {
                                section_heading(
                                    ui,
                                    SettingsSection::Overview.label(),
                                    "Telex cho Windows 64-bit. Chọn một cơ chế và dùng ngay.",
                                );
                                surface(ui, |ui| {
                                    toggle_row(
                                        ui,
                                        "Bật gõ tiếng Việt",
                                        "Tắt để gõ tiếng Anh hoàn toàn. Phím tắt toàn cục cũng bật/tắt mục này.",
                                        &mut draft.enabled,
                                    );
                                });
                                ui.add_space(24.0);
                                group_title(ui, "Hiện tại");
                                ui.add_space(6.0);
                                let active = match backend.active() {
                                    Some(Backend::Hook) => "Hook",
                                    Some(Backend::Tsf) => "TSF",
                                    None => "Chưa chạy",
                                };
                                let registered = hotkeys
                                    .current()
                                    .map_or("Không có", |hotkey| hotkey.label.as_str());
                                key_value_row(ui, "Cơ chế đang chạy", active);
                                ui.add_space(4.0);
                                key_value_row(ui, "Phím tắt toàn cục", registered);
                                ui.add_space(24.0);
                                group_title(ui, "Cơ chế đang chọn");
                                ui.add_space(4.0);
                                match draft.backend {
                                    Backend::Hook => {
                                        ui.label(
                                            egui::RichText::new(
                                                "Hook bắt phím ở mức hệ thống trong tray, không cần đăng ký TSF.",
                                            )
                                            .size(13.0)
                                            .color(TEXT),
                                        );
                                        ui.add_space(4.0);
                                        muted_note(
                                            ui,
                                            "Để gõ trong ứng dụng Administrator, khởi động lại tray bằng quyền Administrator ở mục Hệ thống.",
                                        );
                                    }
                                    Backend::Tsf => {
                                        ui.label(
                                            egui::RichText::new(
                                                "TSF là text service tích hợp vào Windows.",
                                            )
                                            .size(13.0)
                                            .color(TEXT),
                                        );
                                        ui.add_space(4.0);
                                        muted_note(
                                            ui,
                                            "Cần đăng ký TSF, thêm S-EV Vietnamese trong bàn phím Windows và chọn S-EV. Chỉ một cơ chế chạy tại một thời điểm.",
                                        );
                                    }
                                }
                            }
                            SettingsSection::Hotkeys => {
                                section_heading(
                                    ui,
                                    SettingsSection::Hotkeys.label(),
                                    "Một phím tắt toàn cục để bật hoặc tắt nhanh chế độ gõ tiếng Việt.",
                                );
                                group_title(ui, "Phím chuyển Bật / Tắt");
                                ui.add_space(4.0);
                                muted_note(ui, "Để trống nếu không muốn dùng phím tắt toàn cục.");
                                ui.add_space(8.0);
                                ui.add(
                                    egui::TextEdit::singleline(&mut draft.toggle_hotkey)
                                        .hint_text("Ví dụ: Ctrl+Shift+V")
                                        .desired_width(360.0)
                                        .margin(egui::Margin::symmetric(12, 9)),
                                );
                                ui.add_space(8.0);
                                muted_note(
                                    ui,
                                    "Ví dụ: Ctrl+Shift+V, Alt+F8 hoặc F8. Phím tắt được áp dụng sau khi bấm Lưu cài đặt.",
                                );
                                ui.add_space(22.0);
                                let registered = hotkeys
                                    .current()
                                    .map_or("Không có", |hotkey| hotkey.label.as_str());
                                group_title(ui, "Đang đăng ký");
                                ui.add_space(4.0);
                                ui.label(egui::RichText::new(registered).size(13.0).color(TEXT));
                            }
                            SettingsSection::Apps => {
                                section_heading(
                                    ui,
                                    SettingsSection::Apps.label(),
                                    "Ứng dụng dưới đây nhận phím nguyên văn, không qua S-EV.",
                                );
                                group_title(ui, "Đang loại trừ");
                                ui.add_space(6.0);
                                let mut remove_index = None;
                                let apps = draft.excluded_apps.clone();
                                if apps.is_empty() {
                                    muted_note(ui, "Chưa loại trừ ứng dụng nào.");
                                    ui.add_space(10.0);
                                } else {
                                    for (index, app) in apps.iter().enumerate() {
                                        egui::Frame::new()
                                            .fill(SURFACE)
                                            .corner_radius(7.0)
                                            .inner_margin(egui::Margin::symmetric(14, 10))
                                            .show(ui, |ui| {
                                                ui.horizontal(|ui| {
                                                    ui.label(
                                                        egui::RichText::new(app.as_str())
                                                            .size(13.0)
                                                            .color(TEXT),
                                                    );
                                                    ui.with_layout(
                                                        egui::Layout::right_to_left(
                                                            egui::Align::Center,
                                                        ),
                                                        |ui| {
                                                            if ui
                                                                .add(text_button("Xóa", DANGER))
                                                                .clicked()
                                                            {
                                                                remove_index = Some(index);
                                                            }
                                                        },
                                                    );
                                                });
                                            });
                                        ui.add_space(6.0);
                                    }
                                }
                                if let Some(index) = remove_index {
                                    draft.remove_exclusion(index);
                                }
                                ui.add_space(16.0);
                                group_title(ui, "Thêm ứng dụng");
                                ui.add_space(4.0);
                                muted_note(
                                    ui,
                                    "Nhập tên file .exe, ví dụ chrome.exe hoặc notepad.exe.",
                                );
                                ui.add_space(8.0);
                                let mut add = false;
                                ui.horizontal(|ui| {
                                    let response = ui.add(
                                        egui::TextEdit::singleline(&mut draft.new_exclusion)
                                            .hint_text("chrome.exe")
                                            .desired_width(280.0)
                                            .margin(egui::Margin::symmetric(12, 9)),
                                    );
                                    let enter = response.lost_focus()
                                        && ui.input(|input| input.key_pressed(egui::Key::Enter));
                                    if ui.add(secondary_button("Thêm")).clicked() || enter {
                                        add = true;
                                    }
                                });
                                if add {
                                    if let Err(err) = draft.add_new_exclusion() {
                                        *error = Some(err.to_string());
                                    } else {
                                        *error = None;
                                    }
                                }
                                ui.add_space(8.0);
                                ui.horizontal(|ui| {
                                    if ui.add(secondary_button("Thêm app hiện tại")).clicked() {
                                        match foreground.last_app().map(str::to_owned) {
                                            Some(name) => match draft.add_foreground_exclusion(&name)
                                            {
                                                Ok(()) => *error = None,
                                                Err(err) => *error = Some(err.to_string()),
                                            },
                                            None => {
                                                *error = Some(
                                                    "No previously active app is available yet. Switch to the app you want to exclude, then return here."
                                                        .to_owned(),
                                                )
                                            }
                                        }
                                    }
                                    if let Some(app) = foreground.last_app() {
                                        muted_note(ui, &format!("Vừa hoạt động: {app}"));
                                    }
                                });
                                ui.add_space(22.0);
                                group_title(ui, "Tương thích EVKey");
                                ui.add_space(4.0);
                                if let Some(path) = evkey_path.as_deref() {
                                    match sev_config::evkey::load_exclusions(path) {
                                        Ok(evkey_apps) => {
                                            muted_note(
                                                ui,
                                                &format!(
                                                    "Tìm thấy {} — {} ứng dụng đang tắt tiếng Việt (vn=2).",
                                                    path.display(),
                                                    evkey_apps.len()
                                                ),
                                            );
                                            ui.add_space(8.0);
                                            ui.horizontal_wrapped(|ui| {
                                                if ui
                                                    .add(secondary_button("Nhập từ EVKey"))
                                                    .clicked()
                                                {
                                                    let before = draft.excluded_apps.len();
                                                    *error = None;
                                                    for app in &evkey_apps {
                                                        if let Err(err) = draft.add_exclusion(app) {
                                                            *error = Some(err.to_string());
                                                            break;
                                                        }
                                                    }
                                                    let added = draft
                                                        .excluded_apps
                                                        .len()
                                                        .saturating_sub(before);
                                                    *status = Some(format!(
                                                        "Đã nhập {added} ứng dụng từ EVKey. Bấm Lưu cài đặt để áp dụng."
                                                    ));
                                                }
                                                if ui
                                                    .add(secondary_button(
                                                        "Ghi danh sách hiện tại sang EVKey",
                                                    ))
                                                    .clicked()
                                                {
                                                    if draft.excluded_apps.is_empty() {
                                                        *error = Some(
                                                            "Chưa có ứng dụng nào để ghi sang EVKey."
                                                                .to_owned(),
                                                        );
                                                        *status = None;
                                                    } else {
                                                        match sev_config::evkey::save_merged_exclusions(
                                                            path,
                                                            &draft.excluded_apps,
                                                        ) {
                                                            Ok(()) => {
                                                                *error = None;
                                                                *status = Some(format!(
                                                                    "Đã ghi {} ứng dụng sang EVKey (sao lưu setting.tree.bak).",
                                                                    draft.excluded_apps.len()
                                                                ));
                                                            }
                                                            Err(err) => {
                                                                *error = Some(format!(
                                                                    "Không ghi được setting.tree của EVKey: {err}"
                                                                ));
                                                                *status = None;
                                                            }
                                                        }
                                                    }
                                                }
                                            });
                                            ui.add_space(6.0);
                                            muted_note(
                                                ui,
                                                "Nhập thêm các app EVKey đang tắt vào danh sách S-EV. Ghi cập nhật special_cases trong setting.tree và giữ bản sao lưu setting.tree.bak; nên đóng EVKey trước khi ghi.",
                                            );
                                        }
                                        Err(err) => {
                                            muted_note(
                                                ui,
                                                &format!(
                                                    "Không đọc được {}: {err}",
                                                    path.display()
                                                ),
                                            );
                                        }
                                    }
                                } else {
                                    muted_note(
                                        ui,
                                        "Không tìm thấy setting.tree của EVKey. Đặt biến EVKEY_DIR hoặc EVKEY_SETTING nếu EVKey cài ở vị trí khác.",
                                    );
                                }
                            }
                            SettingsSection::System => {
                                section_heading(
                                    ui,
                                    SettingsSection::System.label(),
                                    "Đăng ký TSF, quyền Administrator và tệp cấu hình portable.",
                                );
                                group_title(ui, "Text Services Framework (TSF)");
                                ui.add_space(4.0);
                                let (state_text, state_color) =
                                    match (tsf_state.registered, tsf_state.enabled) {
                                        (false, _) => ("Chưa đăng ký", MUTED),
                                        (true, false) => (
                                            "Đã đăng ký nhưng chưa bật trong bàn phím Windows",
                                            WARNING,
                                        ),
                                        (true, true) => (
                                            "Đã đăng ký và đã bật trong bàn phím Windows",
                                            SUCCESS,
                                        ),
                                    };
                                ui.horizontal(|ui| {
                                    status_dot(ui, state_color);
                                    ui.label(
                                        egui::RichText::new(state_text).size(13.0).color(TEXT),
                                    )
                                    .on_hover_text(tsf_admin::state_label(*tsf_state));
                                });
                                ui.add_space(8.0);
                                ui.horizontal_wrapped(|ui| {
                                    if ui
                                        .add_enabled(
                                            !tsf_state.registered,
                                            primary_button("Đăng ký TSF (Quản trị)"),
                                        )
                                        .clicked()
                                    {
                                        tsf_action = Some(TsfAdminAction::Register);
                                    }
                                    if ui
                                        .add_enabled(
                                            tsf_state.registered,
                                            secondary_button("Gỡ đăng ký TSF (Quản trị)"),
                                        )
                                        .clicked()
                                    {
                                        tsf_action = Some(TsfAdminAction::Unregister);
                                    }
                                    if ui
                                        .add(secondary_button("Mở cài đặt bàn phím Windows"))
                                        .clicked()
                                    {
                                        open_keyboard = true;
                                    }
                                });
                                ui.add_space(8.0);
                                muted_note(
                                    ui,
                                    "Windows sẽ hỏi UAC. Giữ nguyên vị trí sev_tsf.dll sau khi đăng ký. Trong Windows Settings, thêm và bật S-EV Vietnamese dưới English (United States) rồi chọn S-EV.",
                                );
                                ui.add_space(24.0);
                                group_title(ui, "Hook và quyền Administrator");
                                ui.add_space(4.0);
                                muted_note(
                                    ui,
                                    "Hook chỉ gõ được vào ứng dụng Administrator khi tray cũng chạy Administrator. Windows sẽ hỏi UAC.",
                                );
                                ui.add_space(8.0);
                                if controller.restart_elevated_available() {
                                    if ui
                                        .add(secondary_button(
                                            "Khởi động lại bằng quyền Administrator",
                                        ))
                                        .clicked()
                                    {
                                        restart = true;
                                    }
                                } else {
                                    muted_note(ui, "Khả dụng khi cơ chế đã lưu là Hook.");
                                }
                                ui.add_space(24.0);
                                group_title(ui, "Tệp cấu hình");
                                ui.add_space(4.0);
                                ui.label(
                                    egui::RichText::new(controller.path().display().to_string())
                                        .monospace()
                                        .size(12.5)
                                        .color(TEXT),
                                );
                                ui.add_space(4.0);
                                muted_note(
                                    ui,
                                    "sev.json nằm cạnh sev-tray.exe; thư mục phải ghi được. Nếu lưu thất bại, cấu hình cũ được giữ nguyên.",
                                );
                            }
                            SettingsSection::About => {
                                section_heading(
                                    ui,
                                    SettingsSection::About.label(),
                                    "Bộ gõ Tiếng Việt Telex cho Windows 64-bit.",
                                );
                                group_title(ui, "S-EV");
                                ui.add_space(4.0);
                                muted_note(
                                    ui,
                                    &format!(
                                        "Phiên bản {} — viết bằng Rust, giao diện tham khảo EVKey.",
                                        env!("CARGO_PKG_VERSION")
                                    ),
                                );
                                ui.add_space(20.0);
                                group_title(ui, "Điểm chính");
                                ui.add_space(6.0);
                                for line in [
                                    "Telex linh hoạt: phím dấu và phím mũ/móc gõ trước hoặc sau phụ âm cuối.",
                                    "Đặt dấu kiểu cũ: hòa, thúy, khỏe; âm tiết đóng đặt dấu ở nguyên âm cuối: đoạn, toán.",
                                    "Hai cơ chế Hook và TSF, chỉ một cơ chế chạy tại một thời điểm.",
                                    "Loại trừ theo ứng dụng .exe, nhập và ghi danh sách tương thích setting.tree của EVKey.",
                                    "Phím tắt toàn cục tùy chọn và cấu hình portable sev.json cạnh sev-tray.exe.",
                                ] {
                                    ui.label(
                                        egui::RichText::new(line).size(13.0).color(TEXT),
                                    );
                                    ui.add_space(7.0);
                                }
                                ui.add_space(14.0);
                                group_title(ui, "Dùng chung với bộ gõ khác");
                                ui.add_space(4.0);
                                muted_note(
                                    ui,
                                    "Chỉ chọn một bộ gõ tại một thời điểm. Tắt các bộ gõ khác như EVKey khi đang dùng S-EV, đặc biệt khi cả hai cùng đăng ký dưới English (United States).",
                                );
                            }
                        });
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
            let actual = ui
                .ctx()
                .input(|input| input.viewport().inner_rect.map(|rect| rect.size()));
            self.ensure_window_size(ui.ctx(), actual);
            self.draw_settings(ui);
        } else if self.hide_frames > 0 {
            ui.ctx()
                .send_viewport_cmd(egui::ViewportCommand::Visible(false));
            self.hide_frames -= 1;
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
        window_sized: false,
        hide_frames: 3,
        section: SettingsSection::default(),
        evkey_path: crate::evkey::find_setting_path(),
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
            .with_title("S-EV Bộ gõ Tiếng Việt")
            .with_inner_size([920.0, 700.0])
            .with_resizable(false)
            .with_visible(false),
        persist_window: false,
        centered: true,
        ..Default::default()
    };
    let app_result = eframe::run_native(
        "S-EV Tray",
        options,
        Box::new(move |creation| {
            setup_fonts(&creation.egui_ctx);
            setup_style(&creation.egui_ctx);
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
