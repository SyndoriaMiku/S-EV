//! Tray icon, settings window, and runtime wiring.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::Duration;

use eframe::egui;
use sev_config::{Backend, Config, InputMethod};
use sev_hook::ElevationError;
use tray_icon::{Icon, TrayIcon, TrayIconBuilder, TrayIconEvent};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, FindWindowW, GWL_EXSTYLE, GetForegroundWindow, GetWindowLongPtrW,
    GetWindowThreadProcessId, HWND_NOTOPMOST, HWND_TOPMOST, SW_SHOW, SWP_FRAMECHANGED,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
};

use crate::backend::{BackendManager, BackendOps, SystemOps};
use crate::picker::{self, PickerOutcome};
use crate::settings::{
    HotkeyApi, HotkeyController, SettingsController, SettingsDraft, SystemHotkeyApi,
    resolve_config_path, tooltip_detail, tray_tooltip,
};
use crate::single_instance::{
    InstanceBackend, RestartOutcome, SingleInstance, TrayInstance, WindowsInstanceBackend,
};
use crate::support::{self, BundleResult};
use crate::tsf_admin::{self, SystemTsfAdmin, TsfAdminAction, TsfAdminOps, TsfState};
use crate::update::{self, UpdateOutcome};

const TRAY_ICON_V: &[u8] = include_bytes!("../assets/tray-v.rgba");
const TRAY_ICON_E: &[u8] = include_bytes!("../assets/tray-e.rgba");
const TRAY_ICON_SIZE: u32 = 32;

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
const E_BLUE: egui::Color32 = egui::Color32::from_rgb(46, 123, 192);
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

fn tray_icon(enabled: bool) -> Result<Icon, String> {
    let rgba = if enabled { TRAY_ICON_V } else { TRAY_ICON_E };
    Icon::from_rgba(rgba.to_vec(), TRAY_ICON_SIZE, TRAY_ICON_SIZE)
        .map_err(|err| format!("could not create tray icon: {err}"))
}

fn own_window() -> Option<windows::Win32::Foundation::HWND> {
    let title = windows::core::w!("S-EV Bộ gõ Tiếng Việt");
    let class = windows::core::w!("Window Class");
    // SAFETY: both pointers are valid NUL-terminated UTF-16 string literals.
    let hwnd = unsafe { FindWindowW(class, title) }.ok()?;
    (!hwnd.0.is_null()).then_some(hwnd)
}

fn apply_popup_chrome(compact: bool) {
    let Some(hwnd) = own_window() else {
        return;
    };
    // SAFETY: hwnd belongs to this process; style flags are updated on the live window.
    unsafe {
        let current = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        let next = if compact {
            (current | WS_EX_TOOLWINDOW.0 | WS_EX_TOPMOST.0) & !WS_EX_APPWINDOW.0
        } else {
            (current & !WS_EX_TOOLWINDOW.0) | WS_EX_APPWINDOW.0
        };
        if next == current {
            return;
        }
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, next as isize);
        let after = if compact {
            Some(HWND_TOPMOST)
        } else {
            Some(HWND_NOTOPMOST)
        };
        let _ = SetWindowPos(
            hwnd,
            after,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
}

fn activate_own_window() {
    let Some(hwnd) = own_window() else {
        return;
    };
    // SAFETY: hwnd belongs to this process; attaching to the current foreground thread
    // lets SetForegroundWindow bring the tray window forward when Windows foreground lock is active.
    unsafe {
        let foreground = GetForegroundWindow();
        let foreground_thread = GetWindowThreadProcessId(foreground, None);
        let current_thread = GetCurrentThreadId();
        if foreground_thread != 0 && foreground_thread != current_thread {
            let _ = AttachThreadInput(current_thread, foreground_thread, true);
        }
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
        if foreground_thread != 0 && foreground_thread != current_thread {
            let _ = AttachThreadInput(current_thread, foreground_thread, false);
        }
    }
}

fn create_tray(enabled: bool) -> Result<TrayIcon, String> {
    let icon = tray_icon(enabled)?;
    TrayIconBuilder::new()
        .with_tooltip("S-EV IME")
        .with_icon(icon)
        .build()
        .map_err(|err| format!("could not create tray icon: {err}"))
}

fn apply_services_with_diagnostic<H: HotkeyApi, O: BackendOps>(
    hotkeys: &mut HotkeyController<H>,
    method_hotkeys: &mut HotkeyController<H>,
    backend: &mut BackendManager<O>,
    config: &Config,
) -> Result<Option<String>, String> {
    let diagnostic = hotkeys
        .apply_configured(config.toggle_hotkey.as_deref())
        .map_err(|error| error.to_string())?;
    let method_diagnostic = method_hotkeys
        .apply_configured(config.toggle_method_hotkey.as_deref())
        .map_err(|error| error.to_string())?;
    backend.apply(config).map_err(|error| error.to_string())?;
    Ok(diagnostic.or(method_diagnostic))
}

fn apply_services<H: HotkeyApi, O: BackendOps>(
    hotkeys: &mut HotkeyController<H>,
    method_hotkeys: &mut HotkeyController<H>,
    backend: &mut BackendManager<O>,
    config: &Config,
) -> Result<(), String> {
    apply_services_with_diagnostic(hotkeys, method_hotkeys, backend, config).map(|_| ())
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
    let width = (ui.available_width() - 36.0).max(0.0);
    egui::Frame::new()
        .fill(SURFACE)
        .corner_radius(10.0)
        .inner_margin(egui::Margin::symmetric(18, 16))
        .show(ui, |ui| {
            ui.set_min_width(width);
            add(ui)
        })
        .inner
}

fn section_heading(ui: &mut egui::Ui, title: &str) {
    ui.label(
        egui::RichText::new(title)
            .font(display_font(27.0))
            .color(TEXT),
    );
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

fn split_hotkey(input: &str) -> (bool, bool, bool, bool, String) {
    let mut ctrl = false;
    let mut shift = false;
    let mut alt = false;
    let mut win = false;
    let mut key = String::new();
    for raw in input.split('+') {
        let token = raw.trim();
        if token.is_empty() {
            continue;
        }
        match token.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => ctrl = true,
            "shift" => shift = true,
            "alt" => alt = true,
            "win" | "windows" => win = true,
            _ if key.is_empty() => key = token.to_ascii_uppercase(),
            _ => {}
        }
    }
    (ctrl, shift, alt, win, key)
}

fn compose_hotkey(ctrl: bool, shift: bool, alt: bool, win: bool, key: &str) -> String {
    let key = key.trim().to_ascii_uppercase();
    let mut parts = Vec::new();
    if ctrl {
        parts.push("Ctrl");
    }
    if alt {
        parts.push("Alt");
    }
    if shift {
        parts.push("Shift");
    }
    if win {
        parts.push("Win");
    }
    if !key.is_empty() {
        parts.push(key.as_str());
    }
    parts.join("+")
}

fn modifier_checkbox(ui: &mut egui::Ui, label: &str, checked: &mut bool) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 7.0;
        let (rect, response) = ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::click());
        let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
        if response.clicked() {
            *checked = !*checked;
            changed = true;
        }
        let painter = ui.painter();
        painter.rect_filled(
            rect,
            egui::CornerRadius::same(4),
            if *checked { ACCENT } else { INPUT_BG },
        );
        painter.rect_stroke(
            rect,
            egui::CornerRadius::same(4),
            egui::Stroke::new(1.0, if *checked { ACCENT } else { BORDER }),
            egui::StrokeKind::Inside,
        );
        if *checked {
            let stroke = egui::Stroke::new(2.0, ON_ACCENT);
            let left = rect.left() + 4.5;
            let middle = rect.left() + 8.0;
            let right = rect.right() - 4.0;
            let top = rect.top() + 4.5;
            let bottom = rect.bottom() - 4.0;
            painter.line_segment(
                [
                    egui::pos2(left, rect.center().y),
                    egui::pos2(middle, bottom),
                ],
                stroke,
            );
            painter.line_segment([egui::pos2(middle, bottom), egui::pos2(right, top)], stroke);
        }
        let label_response = ui
            .add(
                egui::Label::new(egui::RichText::new(label).size(13.5).color(TEXT))
                    .sense(egui::Sense::click()),
            )
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        if label_response.clicked() {
            *checked = !*checked;
            changed = true;
        }
    });
    changed
}

fn hotkey_editor(ui: &mut egui::Ui, value: &mut String) {
    let (mut ctrl, mut shift, mut alt, mut win, mut key) = split_hotkey(value);
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 10.0;
        changed |= modifier_checkbox(ui, "Ctrl", &mut ctrl);
        changed |= modifier_checkbox(ui, "Shift", &mut shift);
        changed |= modifier_checkbox(ui, "Alt", &mut alt);
        changed |= modifier_checkbox(ui, "Win", &mut win);
        ui.label(egui::RichText::new("+").size(15.0).color(MUTED));
        let mut key_text = key.clone();
        egui::Frame::new()
            .fill(INPUT_BG)
            .corner_radius(6.0)
            .inner_margin(egui::Margin::symmetric(8, 4))
            .show(ui, |ui| {
                ui.add_sized(
                    [92.0, 26.0],
                    egui::TextEdit::singleline(&mut key_text)
                        .frame(egui::Frame::NONE)
                        .align(egui::Align2::CENTER_CENTER)
                        .hint_text("Không")
                        .font(strong_font(13.0)),
                );
            });
        if key_text != key {
            key = key_text
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect::<String>()
                .to_ascii_uppercase()
                .chars()
                .take(3)
                .collect();
            changed = true;
        }
    });
    if changed {
        *value = compose_hotkey(ctrl, shift, alt, win, &key);
    }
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

fn method_combo(ui: &mut egui::Ui, id: &str, value: &mut InputMethod, width: f32) -> bool {
    let before = *value;
    egui::ComboBox::from_id_salt(id)
        .selected_text(
            egui::RichText::new(value.label())
                .font(strong_font(13.0))
                .color(TEXT),
        )
        .width(width)
        .show_ui(ui, |ui| {
            ui.selectable_value(value, InputMethod::Telex, "Telex");
            ui.selectable_value(value, InputMethod::Vni, "VNI");
        });
    before != *value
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

#[derive(Clone, Copy)]
enum PanelIcon {
    Keyboard,
    Apps,
    Sliders,
    Shield,
    Power,
    Info,
}

fn paint_panel_icon(
    painter: &egui::Painter,
    center: egui::Pos2,
    kind: PanelIcon,
    color: egui::Color32,
) {
    let stroke = egui::Stroke::new(1.7, color);
    match kind {
        PanelIcon::Keyboard => {
            let rect = egui::Rect::from_center_size(center, egui::vec2(22.0, 14.0));
            painter.rect_stroke(
                rect,
                egui::CornerRadius::same(3),
                stroke,
                egui::StrokeKind::Inside,
            );
            for row in 0..2 {
                let y = center.y - 2.5 + row as f32 * 5.0;
                for col in 0..3 {
                    let x = center.x - 6.0 + col as f32 * 6.0;
                    painter.rect_filled(
                        egui::Rect::from_center_size(egui::pos2(x, y), egui::vec2(2.2, 2.2)),
                        egui::CornerRadius::same(1),
                        color,
                    );
                }
            }
        }
        PanelIcon::Apps => {
            for (dx, dy) in [(-5.0, -5.0), (5.0, -5.0), (-5.0, 5.0), (5.0, 5.0)] {
                painter.rect_filled(
                    egui::Rect::from_center_size(center + egui::vec2(dx, dy), egui::vec2(7.0, 7.0)),
                    egui::CornerRadius::same(2),
                    color,
                );
            }
        }
        PanelIcon::Sliders => {
            for (index, (knob, _)) in [(-4.0, -5.0), (5.0, 0.0), (-1.0, 5.0)]
                .into_iter()
                .enumerate()
            {
                let y = center.y + (index as f32 - 1.0) * 6.0;
                painter.line_segment(
                    [
                        egui::pos2(center.x - 10.0, y),
                        egui::pos2(center.x + 10.0, y),
                    ],
                    stroke,
                );
                painter.circle_filled(egui::pos2(knob, y), 2.6, color);
            }
        }
        PanelIcon::Shield => {
            let points = [
                egui::pos2(center.x, center.y - 10.0),
                egui::pos2(center.x + 9.0, center.y - 6.0),
                egui::pos2(center.x + 7.5, center.y + 4.0),
                egui::pos2(center.x, center.y + 10.0),
                egui::pos2(center.x - 7.5, center.y + 4.0),
                egui::pos2(center.x - 9.0, center.y - 6.0),
                egui::pos2(center.x, center.y - 10.0),
            ];
            painter.add(egui::Shape::line(points.to_vec(), stroke));
        }
        PanelIcon::Power => {
            painter.line_segment(
                [
                    egui::pos2(center.x, center.y - 9.0),
                    egui::pos2(center.x, center.y - 1.0),
                ],
                stroke,
            );
            let mut points = Vec::new();
            for step in 0..=12 {
                let angle = (-60.0 + step as f32 * 280.0 / 12.0).to_radians();
                points.push(egui::pos2(
                    center.x + angle.cos() * 8.5,
                    center.y + angle.sin() * 8.5 + 1.0,
                ));
            }
            painter.add(egui::Shape::line(points, stroke));
        }
        PanelIcon::Info => {
            painter.circle_stroke(center, 9.0, stroke);
            painter.circle_filled(egui::pos2(center.x, center.y - 4.0), 1.4, color);
            painter.line_segment(
                [
                    egui::pos2(center.x, center.y - 1.0),
                    egui::pos2(center.x, center.y + 5.0),
                ],
                stroke,
            );
        }
    }
}

fn compact_tile(
    ui: &mut egui::Ui,
    width: f32,
    height: f32,
    icon: PanelIcon,
    label: &str,
    enabled: bool,
) -> bool {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::click());
    let response = response.on_hover_cursor(if enabled {
        egui::CursorIcon::PointingHand
    } else {
        egui::CursorIcon::NotAllowed
    });
    let hovered = enabled && response.hovered();
    let painter = ui.painter();
    painter.rect_filled(
        rect,
        egui::CornerRadius::same(8),
        if hovered { SURFACE_HOVER } else { SURFACE },
    );
    let icon_color = if !enabled {
        MUTED
    } else if hovered {
        ACCENT
    } else {
        TEXT
    };
    let icon_center = egui::pos2(rect.center().x, rect.center().y - 8.0);
    paint_panel_icon(painter, icon_center, icon, icon_color);
    painter.text(
        egui::pos2(rect.center().x, rect.bottom() - 13.0),
        egui::Align2::CENTER_CENTER,
        label,
        strong_font(11.5),
        if enabled { TEXT } else { MUTED },
    );
    enabled && response.clicked()
}

fn compact_action_row(ui: &mut egui::Ui, icon: PanelIcon, label: &str) -> bool {
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 30.0), egui::Sense::click());
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    if response.hovered() {
        ui.painter()
            .rect_filled(rect, egui::CornerRadius::same(6), SURFACE);
    }
    paint_panel_icon(
        ui.painter(),
        egui::pos2(rect.left() + 14.0, rect.center().y),
        icon,
        if response.hovered() { ACCENT } else { MUTED },
    );
    ui.painter().text(
        egui::pos2(rect.left() + 32.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::proportional(13.0),
        TEXT,
    );
    response.clicked()
}

fn compact_segment(
    ui: &mut egui::Ui,
    text: &str,
    selected: bool,
    color: egui::Color32,
    width: f32,
) -> egui::Response {
    let button = egui::Button::new(egui::RichText::new(text).font(strong_font(12.5)).color(
        if selected {
            egui::Color32::WHITE
        } else {
            MUTED
        },
    ))
    .fill(if selected { color } else { SURFACE })
    .stroke(egui::Stroke::NONE)
    .corner_radius(6.0)
    .min_size(egui::vec2(width, 28.0));
    ui.add(button)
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
    method_hotkeys: &mut HotkeyController<H>,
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
    method_hotkeys.pause();
    let mut paused = config.clone();
    paused.enabled = false;
    if let Err(error) = backend.apply(&paused) {
        let mut message = format!("could not stop input backend before restart: {error}");
        if let Err(restore) = apply_services(hotkeys, method_hotkeys, backend, config) {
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
            match apply_services(hotkeys, method_hotkeys, backend, config) {
                Ok(()) => RestartOutcome::StayedAlive { message },
                Err(error) => RestartOutcome::StayedAlive {
                    message: format!("{message} Could not restore input services: {error}"),
                },
            }
        }
        RestartOutcome::Failed { message } => {
            if instance.is_held() {
                match apply_services(hotkeys, method_hotkeys, backend, config) {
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
    method_hotkeys: HotkeyController<SystemHotkeyApi>,
    hotkey_events: std::sync::mpsc::Receiver<i32>,
    method_hotkey_events: std::sync::mpsc::Receiver<i32>,
    instance: TrayInstance,
    exe: PathBuf,
    tsf_admin: SystemTsfAdmin,
    tsf_state: TsfState,
    tray: Option<TrayIcon>,
    window_visible: bool,
    compact_panel: bool,
    compact_had_focus: bool,
    compact_unfocused_ticks: u8,
    focus_attempts: u8,
    focus_delay: u8,
    last_tray_toggle: Option<std::time::Instant>,
    suppress_tray_click_until: Option<std::time::Instant>,
    shutdown: bool,
    window_sized: bool,
    hide_frames: u8,
    section: SettingsSection,
    evkey_path: Option<PathBuf>,
    picker_rx: Option<Receiver<PickerOutcome>>,
    update_rx: Option<Receiver<UpdateOutcome>>,
    update_message: Option<String>,
    update_error: bool,
    support_rx: Option<Receiver<Result<BundleResult, String>>>,
    error: Option<String>,
    status: Option<String>,
}

impl TrayApp {
    fn update_tooltip(&mut self, config: &Config) {
        let text = tooltip_text(config, self.error.as_deref(), self.status.as_deref());
        if let Some(tray) = &self.tray {
            let _ = tray.set_tooltip(Some(text));
            if let Ok(icon) = tray_icon(config.enabled) {
                let _ = tray.set_icon(Some(icon));
            }
        }
    }

    fn commit(&mut self, next: &SettingsDraft) -> Option<Config> {
        let Self {
            controller,
            draft,
            backend,
            hotkeys,
            method_hotkeys,
            exe,
            error,
            status,
            ..
        } = self;
        let result = controller.commit(next, |config| {
            apply_services(hotkeys, method_hotkeys, backend, config)?;
            crate::startup::apply(config.start_with_windows, exe)
        });
        match result {
            Ok(config) => {
                *draft = SettingsDraft::from_config(&config);
                *error = None;
                let notice = backend.take_notice();
                *status = Some(notice.unwrap_or_else(|| "Đã lưu cài đặt".to_owned()));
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
                method_hotkeys,
                error,
                status,
                ..
            } = self;
            match controller.toggle_enabled(draft, |config| {
                apply_services(hotkeys, method_hotkeys, backend, config)
            }) {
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

    fn toggle_input_method(&mut self) {
        let outcome = {
            let Self {
                controller,
                draft,
                backend,
                hotkeys,
                method_hotkeys,
                error,
                status,
                ..
            } = self;
            match controller.toggle_input_method(draft, |config| {
                apply_services(hotkeys, method_hotkeys, backend, config)
            }) {
                Ok(config) => {
                    *error = None;
                    *status = Some(format!(
                        "Đã chuyển kiểu gõ sang {}",
                        config.input_method.label()
                    ));
                    Some(config)
                }
                Err(err) => {
                    *error = Some(err.to_string());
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
            &mut self.method_hotkeys,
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
        self.open_settings_at(ctx, self.section);
    }

    fn open_settings_at(&mut self, ctx: &egui::Context, section: SettingsSection) {
        self.tsf_state = self.tsf_admin.state();
        self.compact_panel = false;
        self.compact_had_focus = false;
        self.compact_unfocused_ticks = 0;
        self.focus_attempts = 4;
        self.focus_delay = 1;
        self.hide_frames = 0;
        self.section = section;
        apply_popup_chrome(false);
        ctx.send_viewport_cmd(egui::ViewportCommand::Decorations(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
            egui::WindowLevel::Normal,
        ));
        self.apply_window_size(ctx);
        self.window_visible = true;
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    }

    fn hide_window(&mut self, ctx: &egui::Context) {
        self.window_visible = false;
        self.compact_panel = false;
        self.compact_had_focus = false;
        self.compact_unfocused_ticks = 0;
        self.focus_attempts = 0;
        self.focus_delay = 0;
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
    }

    fn apply_compact_window(&mut self, ctx: &egui::Context) {
        const WIDTH: f32 = 360.0;
        const HEIGHT: f32 = 466.0;
        ctx.send_viewport_cmd(egui::ViewportCommand::Decorations(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
            egui::WindowLevel::AlwaysOnTop,
        ));
        ctx.send_viewport_cmd(egui::ViewportCommand::Resizable(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(WIDTH, HEIGHT)));
        if let Some(monitor) = ctx.input(|input| input.viewport().monitor_size) {
            let position = egui::pos2(
                (monitor.x - WIDTH - 12.0).max(0.0),
                (monitor.y - HEIGHT - 64.0).max(0.0),
            );
            ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(position));
        }
    }

    fn toggle_compact_panel(&mut self, ctx: &egui::Context) {
        if self.compact_panel && self.window_visible {
            self.hide_window(ctx);
            return;
        }
        self.tsf_state = self.tsf_admin.state();
        self.compact_panel = true;
        self.compact_had_focus = false;
        self.compact_unfocused_ticks = 0;
        self.focus_attempts = 4;
        self.focus_delay = 1;
        self.hide_frames = 0;
        self.window_visible = true;
        apply_popup_chrome(true);
        self.apply_compact_window(ctx);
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

    fn start_picker(&mut self) {
        if self.picker_rx.is_none() {
            self.picker_rx = Some(picker::start());
            self.error = None;
            self.status = None;
        }
    }

    fn poll_picker(&mut self) {
        let received = match self.picker_rx.as_ref() {
            Some(receiver) => match receiver.try_recv() {
                Ok(outcome) => Some(Some(outcome)),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some(None),
            },
            None => None,
        };
        match received {
            None => {}
            Some(None) => {
                self.picker_rx = None;
                self.error = Some("Bộ chọn cửa sổ đã dừng.".to_owned());
            }
            Some(Some(outcome)) => {
                self.picker_rx = None;
                match outcome {
                    PickerOutcome::Picked(name) => {
                        self.draft.new_exclusion = name;
                        self.error = None;
                        self.status = Some(format!(
                            "Đã chọn {}. Bấm Thêm để xác nhận loại trừ ứng dụng.",
                            self.draft.new_exclusion
                        ));
                    }
                    PickerOutcome::Cancelled => {}
                    PickerOutcome::Failed(message) => self.error = Some(message),
                }
            }
        }
    }

    fn start_support_bundle(&mut self) {
        if self.support_rx.is_some() {
            return;
        }
        let (sender, receiver) = std::sync::mpsc::channel();
        let exe = self.exe.clone();
        let config = self.controller.config().clone();
        let tsf = self.tsf_state;
        let error = self.error.clone();
        let status = self.status.clone();
        self.support_rx = Some(receiver);
        self.error = None;
        self.status = Some("Đang tạo gói hỗ trợ...".to_owned());
        std::thread::spawn(move || {
            let result = support::run(&exe, &config, tsf, error.as_deref(), status.as_deref());
            let _ = sender.send(result);
        });
    }

    fn poll_support_bundle(&mut self) {
        let received = match self.support_rx.as_ref() {
            Some(receiver) => match receiver.try_recv() {
                Ok(result) => Some(Some(result)),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some(None),
            },
            None => None,
        };
        match received {
            None => {}
            Some(None) => {
                self.support_rx = None;
                self.error = Some("Tiến trình tạo gói hỗ trợ đã dừng bất thường.".to_owned());
                self.status = None;
            }
            Some(Some(Ok(bundle))) => {
                self.support_rx = None;
                self.error = None;
                self.status = Some(if bundle.folder_opened {
                    format!(
                        "Đã tạo gói hỗ trợ {} và mở thư mục chứa file.",
                        bundle
                            .path
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                    )
                } else {
                    format!(
                        "Đã tạo gói hỗ trợ: {} (không mở được Explorer).",
                        bundle.path.display()
                    )
                });
            }
            Some(Some(Err(error))) => {
                self.support_rx = None;
                self.error = Some(error);
                self.status = None;
            }
        }
    }

    fn start_update(&mut self) {
        if self.update_rx.is_some() {
            return;
        }
        let (sender, receiver) = std::sync::mpsc::channel();
        self.update_rx = Some(receiver);
        self.update_message = Some("Đang kiểm tra bản cập nhật...".to_owned());
        self.update_error = false;
        let exe = self.exe.clone();
        std::thread::spawn(move || {
            let outcome = update::run(env!("CARGO_PKG_VERSION"), &exe);
            let _ = sender.send(outcome);
        });
    }

    fn poll_update(&mut self, ctx: &egui::Context) {
        let received = match self.update_rx.as_ref() {
            Some(receiver) => match receiver.try_recv() {
                Ok(outcome) => Some(Some(outcome)),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some(None),
            },
            None => None,
        };
        match received {
            None => {}
            Some(None) => {
                self.update_rx = None;
                self.update_error = true;
                self.update_message = Some("Tiến trình cập nhật đã dừng bất thường.".to_owned());
            }
            Some(Some(outcome)) => {
                self.update_rx = None;
                match outcome {
                    UpdateOutcome::UpToDate(tag) => {
                        self.update_error = false;
                        self.update_message =
                            Some(format!("Bạn đang dùng phiên bản mới nhất ({tag})."));
                    }
                    UpdateOutcome::Error(error) => {
                        self.update_error = true;
                        self.update_message = Some(format!("Không cập nhật được: {error}"));
                    }
                    UpdateOutcome::Restarting => {
                        self.update_error = false;
                        self.update_message =
                            Some("Đang khởi động lại để hoàn tất cập nhật...".to_owned());
                        self.shutdown = true;
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                }
            }
        }
    }

    fn handle_tray_events(&mut self, ctx: &egui::Context) {
        let now = std::time::Instant::now();
        let mut open_settings = false;
        let mut toggle_compact = false;
        let mut single_click = false;
        let mut double_click = false;
        while let Ok(event) = TrayIconEvent::receiver().try_recv() {
            match event {
                TrayIconEvent::Click {
                    button: tray_icon::MouseButton::Left,
                    button_state: tray_icon::MouseButtonState::Up,
                    ..
                } => {
                    if self
                        .suppress_tray_click_until
                        .is_some_and(|until| now < until)
                    {
                        continue;
                    }
                    if !double_click {
                        single_click = true;
                    }
                }
                TrayIconEvent::DoubleClick {
                    button: tray_icon::MouseButton::Left,
                    ..
                } => {
                    double_click = true;
                    single_click = false;
                }
                TrayIconEvent::Click {
                    button: tray_icon::MouseButton::Right,
                    button_state: tray_icon::MouseButtonState::Up,
                    ..
                } => {
                    toggle_compact = true;
                }
                _ => {}
            }
        }
        if double_click {
            if self
                .last_tray_toggle
                .is_some_and(|at| now.duration_since(at) < Duration::from_millis(800))
            {
                self.toggle_enabled();
            }
            self.last_tray_toggle = None;
            self.suppress_tray_click_until = Some(now + Duration::from_millis(450));
            open_settings = true;
        } else if single_click {
            self.toggle_enabled();
            self.last_tray_toggle = Some(now);
        }
        if open_settings {
            self.show_settings(ctx);
        }
        if toggle_compact {
            self.toggle_compact_panel(ctx);
        }
    }

    fn handle_hotkey_events(&mut self) {
        let mut toggled = false;
        let mut method_toggled = false;
        while self.hotkey_events.try_recv().is_ok() {
            toggled = true;
        }
        while self.method_hotkey_events.try_recv().is_ok() {
            method_toggled = true;
        }
        if toggled {
            self.toggle_enabled();
        }
        if method_toggled {
            self.toggle_input_method();
        }
    }

    fn draw_compact_panel(&mut self, root_ui: &mut egui::Ui) {
        let ctx = root_ui.ctx().clone();
        let mut toggle_enabled = false;
        let mut set_backend = None;
        let mut set_method = None;
        let mut open_section = None;
        let mut restart = false;
        let mut exit = false;
        {
            let Self {
                controller, draft, ..
            } = self;
            egui::CentralPanel::default()
                .frame(
                    egui::Frame::new()
                        .fill(CONTENT_BG)
                        .inner_margin(egui::Margin::symmetric(16, 14)),
                )
                .show(root_ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("S-EV")
                                .font(display_font(20.0))
                                .color(TEXT),
                        );
                        ui.label(
                            egui::RichText::new("Bộ gõ Tiếng Việt")
                                .size(12.0)
                                .color(MUTED),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(
                                egui::RichText::new(format!("v{}", env!("CARGO_PKG_VERSION")))
                                    .size(11.0)
                                    .color(MUTED),
                            );
                        });
                    });
                    ui.add_space(14.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        if compact_segment(ui, "V", draft.enabled, ACCENT, 58.0).clicked()
                            && !draft.enabled
                        {
                            toggle_enabled = true;
                        }
                        if compact_segment(ui, "E", !draft.enabled, E_BLUE, 58.0).clicked()
                            && draft.enabled
                        {
                            toggle_enabled = true;
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if compact_segment(
                                ui,
                                "TSF",
                                draft.backend == Backend::Tsf,
                                ACCENT,
                                58.0,
                            )
                            .clicked()
                                && draft.backend != Backend::Tsf
                            {
                                set_backend = Some(Backend::Tsf);
                            }
                            if compact_segment(
                                ui,
                                "Hook",
                                draft.backend == Backend::Hook,
                                ACCENT,
                                62.0,
                            )
                            .clicked()
                                && draft.backend != Backend::Hook
                            {
                                set_backend = Some(Backend::Hook);
                            }
                        });
                    });
                    ui.add_space(16.0);
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new("Kiểu gõ").size(11.5).color(MUTED));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let selected = draft.input_method;
                            let mut next = selected;
                            egui::ComboBox::from_id_salt("sev-compact-method")
                                .selected_text(
                                    egui::RichText::new(selected.label())
                                        .font(strong_font(12.5))
                                        .color(TEXT),
                                )
                                .width(76.0)
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(&mut next, InputMethod::Telex, "Telex");
                                    ui.selectable_value(&mut next, InputMethod::Vni, "VNI");
                                });
                            if next != selected {
                                set_method = Some(next);
                            }
                        });
                    });
                    ui.add_space(5.0);
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new("Bảng mã").size(11.5).color(MUTED));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(
                                egui::RichText::new("Unicode")
                                    .font(strong_font(12.5))
                                    .color(TEXT),
                            );
                        });
                    });
                    ui.add_space(14.0);
                    let tile_width = (ui.available_width() - 16.0) / 3.0;
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if compact_tile(ui, tile_width, 66.0, PanelIcon::Keyboard, "Phím tắt", true)
                        {
                            open_section = Some(SettingsSection::Hotkeys);
                        }
                        if compact_tile(ui, tile_width, 66.0, PanelIcon::Apps, "Ứng dụng", true)
                        {
                            open_section = Some(SettingsSection::Apps);
                        }
                        if compact_tile(
                            ui,
                            tile_width,
                            66.0,
                            PanelIcon::Sliders,
                            "Gõ tiếng Việt",
                            true,
                        ) {
                            open_section = Some(SettingsSection::Overview);
                        }
                    });
                    ui.add_space(10.0);
                    if compact_action_row(ui, PanelIcon::Shield, "Hệ thống & TSF") {
                        open_section = Some(SettingsSection::System);
                    }
                    ui.add_space(3.0);
                    if compact_action_row(ui, PanelIcon::Info, "Thông tin S-EV") {
                        open_section = Some(SettingsSection::About);
                    }
                    ui.add_space(12.0);
                    let button_width = (ui.available_width() - 16.0) / 3.0;
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if compact_tile(ui, button_width, 48.0, PanelIcon::Sliders, "Cài đặt", true)
                        {
                            open_section = Some(SettingsSection::Overview);
                        }
                        if compact_tile(
                            ui,
                            button_width,
                            48.0,
                            PanelIcon::Shield,
                            "Quản trị",
                            controller.restart_elevated_available(),
                        ) {
                            restart = true;
                        }
                        if compact_tile(ui, button_width, 48.0, PanelIcon::Power, "Thoát", true) {
                            exit = true;
                        }
                    });
                });
        }
        if toggle_enabled {
            self.toggle_enabled();
        }
        if let Some(backend) = set_backend {
            let mut next = SettingsDraft::from_config(self.controller.config());
            next.backend = backend;
            let saved = self.commit(&next);
            let config = saved.unwrap_or_else(|| self.controller.config().clone());
            self.update_tooltip(&config);
        }
        if let Some(method) = set_method {
            let outcome = self
                .controller
                .set_input_method(&mut self.draft, method, |config| {
                    apply_services(
                        &mut self.hotkeys,
                        &mut self.method_hotkeys,
                        &mut self.backend,
                        config,
                    )
                });
            match outcome {
                Ok(config) => {
                    self.error = None;
                    self.status = Some(format!(
                        "Đã chuyển kiểu gõ sang {}",
                        config.input_method.label()
                    ));
                }
                Err(err) => {
                    self.error = Some(err.to_string());
                }
            }
            let config = self.controller.config().clone();
            self.update_tooltip(&config);
        }
        if let Some(section) = open_section {
            self.open_settings_at(&ctx, section);
        }
        if restart {
            self.request_restart_elevated(&ctx);
        }
        if exit {
            self.shutdown = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    fn draw_settings(&mut self, root_ui: &mut egui::Ui) {
        let ctx = root_ui.ctx().clone();
        let mut save = false;
        let mut restart = false;
        let mut open_keyboard = false;
        let mut tsf_action = None;
        let mut start_picker = false;
        let mut start_update = false;
        let mut start_support = false;
        let picking = self.picker_rx.is_some();
        let updating = self.update_rx.is_some();
        let creating_support = self.support_rx.is_some();
        {
            let Self {
                controller,
                draft,
                backend,
                hotkeys,
                method_hotkeys,
                error,
                status,
                tsf_state,
                section,
                evkey_path,
                update_message,
                update_error,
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
                        header_field(ui, "Kiểu gõ", |ui| {
                            method_combo(ui, "sev-header-method", &mut draft.input_method, 88.0);
                        });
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
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add_sized([132.0, 34.0], primary_button("Lưu cài đặt"))
                            .clicked()
                        {
                            save = true;
                        }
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
                                section_heading(ui, SettingsSection::Overview.label());
                                surface(ui, |ui| {
                                    toggle_row(
                                        ui,
                                        "Bật gõ tiếng Việt",
                                        "",
                                        &mut draft.enabled,
                                    );
                                    ui.add_space(14.0);
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            egui::RichText::new("Kiểu gõ")
                                                .font(strong_font(14.5))
                                                .color(TEXT),
                                        );
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                method_combo(
                                                    ui,
                                                    "sev-overview-method",
                                                    &mut draft.input_method,
                                                    100.0,
                                                );
                                            },
                                        );
                                    });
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
                                let method_hotkey = method_hotkeys
                                    .current()
                                    .map_or("Không có", |hotkey| hotkey.label.as_str());
                                key_value_row(ui, "Cơ chế đang chạy", active);
                                ui.add_space(4.0);
                                key_value_row(
                                    ui,
                                    "Kiểu gõ",
                                    controller.config().input_method.label(),
                                );
                                ui.add_space(4.0);
                                key_value_row(ui, "Phím tắt E/V", registered);
                                ui.add_space(4.0);
                                key_value_row(ui, "Phím tắt Telex/VNI", method_hotkey);
                            }
                            SettingsSection::Hotkeys => {
                                section_heading(ui, SettingsSection::Hotkeys.label());
                                surface(ui, |ui| {
                                    ui.label(
                                        egui::RichText::new("Phím chuyển E/V")
                                            .font(strong_font(14.5))
                                            .color(TEXT),
                                    );
                                    ui.add_space(10.0);
                                    hotkey_editor(ui, &mut draft.toggle_hotkey);
                                });
                                ui.add_space(14.0);
                                surface(ui, |ui| {
                                    ui.label(
                                        egui::RichText::new("Phím chuyển Telex/VNI")
                                            .font(strong_font(14.5))
                                            .color(TEXT),
                                    );
                                    ui.add_space(10.0);
                                    hotkey_editor(ui, &mut draft.toggle_method_hotkey);
                                });
                            }
                            SettingsSection::Apps => {
                                section_heading(ui, SettingsSection::Apps.label());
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
                                ui.add_space(6.0);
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
                                        *status = None;
                                    }
                                }
                                ui.add_space(8.0);
                                ui.horizontal_wrapped(|ui| {
                                    let pick_button = ui.add_enabled(
                                        !picking,
                                        secondary_button("Kéo chọn cửa sổ"),
                                    );
                                    if (pick_button.is_pointer_button_down_on()
                                        || pick_button.clicked())
                                        && !picking
                                    {
                                        start_picker = true;
                                    }
                                    let evkey_button =
                                        ui.add(secondary_button("Nhập từ EVKey"));
                                    let evkey_hover = evkey_path
                                        .as_deref()
                                        .map(|path| path.display().to_string())
                                        .unwrap_or_else(|| {
                                            "Không tìm thấy setting.tree của EVKey.".to_owned()
                                        });
                                    if evkey_button.on_hover_text(evkey_hover).clicked() {
                                        *error = None;
                                        let loaded = match evkey_path.as_deref() {
                                            Some(path) => sev_config::evkey::load_exclusions(path)
                                                .map_err(|err| {
                                                    format!(
                                                        "Không đọc được setting.tree của EVKey: {err}"
                                                    )
                                                }),
                                            None => Err(
                                                "Không tìm thấy setting.tree của EVKey.".to_owned()
                                            ),
                                        };
                                        match loaded {
                                            Ok(evkey_apps) => {
                                                let before = draft.excluded_apps.len();
                                                for app in &evkey_apps {
                                                    if let Err(err) = draft.add_exclusion(app) {
                                                        *error = Some(err.to_string());
                                                        break;
                                                    }
                                                }
                                                if error.is_none() {
                                                    *status = Some(format!(
                                                        "Đã nhập {} ứng dụng từ EVKey. Bấm Lưu cài đặt để áp dụng.",
                                                        draft
                                                            .excluded_apps
                                                            .len()
                                                            .saturating_sub(before)
                                                    ));
                                                }
                                            }
                                            Err(err) => *error = Some(err),
                                        }
                                    }
                                    if picking {
                                        muted_note(
                                            ui,
                                            "Đang chọn cửa sổ — thả chuột lên ứng dụng, chuột phải để hủy.",
                                        );
                                    }
                                });
                            }
                            SettingsSection::System => {
                                section_heading(ui, SettingsSection::System.label());
                                group_title(ui, "Khởi động");
                                ui.add_space(6.0);
                                surface(ui, |ui| {
                                    toggle_row(
                                        ui,
                                        "Khởi động cùng Windows",
                                        "",
                                        &mut draft.start_with_windows,
                                    );
                                });
                                ui.add_space(22.0);
                                group_title(ui, "Text Services Framework (TSF)");
                                ui.add_space(6.0);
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
                                ui.add_space(22.0);
                                group_title(ui, "Hook và quyền Administrator");
                                ui.add_space(6.0);
                                if ui
                                    .add_enabled(
                                        controller.restart_elevated_available(),
                                        secondary_button(
                                            "Khởi động lại bằng quyền Administrator",
                                        ),
                                    )
                                    .clicked()
                                {
                                    restart = true;
                                }
                            }
                            SettingsSection::About => {
                                section_heading(ui, SettingsSection::About.label());
                                surface(ui, |ui| {
                                    ui.label(
                                        egui::RichText::new("S-EV")
                                            .font(display_font(30.0))
                                            .color(TEXT),
                                    );
                                    ui.add_space(4.0);
                                    ui.label(
                                        egui::RichText::new(format!(
                                            "Phiên bản {}",
                                            env!("CARGO_PKG_VERSION")
                                        ))
                                        .size(14.0)
                                        .color(MUTED),
                                    );
                                    ui.add_space(16.0);
                                    let label = if updating {
                                        "Đang cập nhật..."
                                    } else {
                                        "Cập nhật phiên bản"
                                    };
                                    if ui
                                        .add_enabled(!updating, primary_button(label))
                                        .clicked()
                                    {
                                        start_update = true;
                                    }
                                    if let Some(message) = update_message.as_deref() {
                                        ui.add_space(10.0);
                                        ui.label(
                                            egui::RichText::new(message).size(12.5).color(
                                                if *update_error { DANGER } else { MUTED },
                                            ),
                                        );
                                    }
                                    ui.add_space(10.0);
                                    let support_label = if creating_support {
                                        "Đang tạo gói hỗ trợ..."
                                    } else {
                                        "Tạo gói hỗ trợ"
                                    };
                                    if ui
                                        .add_enabled(
                                            !creating_support,
                                            secondary_button(support_label),
                                        )
                                        .clicked()
                                    {
                                        start_support = true;
                                    }
                                });
                            }
                        });
                });
        }
        if start_picker {
            self.start_picker();
        }
        if start_update {
            self.start_update();
        }
        if start_support {
            self.start_support_bundle();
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
        self.poll_picker();
        self.poll_update(ctx);
        self.poll_support_bundle();
        self.handle_tray_events(ctx);
        self.handle_hotkey_events();
        if self.focus_delay > 0 {
            self.focus_delay -= 1;
        } else if self.window_visible && self.focus_attempts > 0 {
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            activate_own_window();
            self.focus_attempts -= 1;
        }
        if self.window_visible {
            apply_popup_chrome(self.compact_panel);
        }
        if self.compact_panel && self.window_visible {
            let focused = ctx.input(|input| input.focused)
                || own_window().is_some_and(|hwnd| hwnd == unsafe { GetForegroundWindow() });
            let escape = ctx.input(|input| input.key_pressed(egui::Key::Escape));
            let mut hide = escape;
            if focused {
                self.compact_had_focus = true;
                self.compact_unfocused_ticks = 0;
                self.focus_attempts = 0;
            } else if self.compact_had_focus && self.focus_attempts == 0 {
                self.compact_unfocused_ticks = self.compact_unfocused_ticks.saturating_add(1);
                if self.compact_unfocused_ticks >= 3 {
                    hide = true;
                }
            }
            if hide {
                self.hide_window(ctx);
            }
        }
        if let Some(notice) = self.backend.take_notice() {
            self.status = Some(notice);
            let config = self.controller.config().clone();
            self.update_tooltip(&config);
        }
        if ctx.input(|input| input.viewport().close_requested()) && !self.shutdown {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.hide_window(ctx);
        }
        ctx.request_repaint_after(Duration::from_millis(30));
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if self.window_visible && !self.shutdown {
            if self.compact_panel {
                self.draw_compact_panel(ui);
            } else {
                let actual = ui
                    .ctx()
                    .input(|input| input.viewport().inner_rect.map(|rect| rect.size()));
                self.ensure_window_size(ui.ctx(), actual);
                self.draw_settings(ui);
            }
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
    let hotkeys = HotkeyController::with_id(hotkey_api, 1);
    let (method_hotkey_api, method_hotkey_events) = SystemHotkeyApi::new();
    let method_hotkeys = HotkeyController::with_id(method_hotkey_api, 2);
    let backend = BackendManager::new(SystemOps::new());
    let mut tsf_admin = SystemTsfAdmin::new(exe.clone());
    let tsf_state = tsf_admin.state();
    let mut app = TrayApp {
        controller,
        draft,
        backend,
        hotkeys,
        method_hotkeys,
        hotkey_events,
        method_hotkey_events,
        instance,
        exe,
        tsf_admin,
        tsf_state,
        tray: None,
        window_visible: false,
        compact_panel: false,
        compact_had_focus: false,
        compact_unfocused_ticks: 0,
        focus_attempts: 0,
        focus_delay: 0,
        last_tray_toggle: None,
        suppress_tray_click_until: None,
        shutdown: false,
        window_sized: false,
        hide_frames: 3,
        section: SettingsSection::default(),
        evkey_path: crate::evkey::find_setting_path(),
        picker_rx: None,
        update_rx: None,
        update_message: None,
        update_error: false,
        support_rx: None,
        error: None,
        status: None,
    };

    let initial = app.controller.config().clone();
    match apply_services_with_diagnostic(
        &mut app.hotkeys,
        &mut app.method_hotkeys,
        &mut app.backend,
        &initial,
    ) {
        Ok(Some(diagnostic)) => app.error = Some(diagnostic),
        Ok(None) => {}
        Err(err) => app.error = Some(err),
    }
    if let Err(err) = crate::startup::apply(initial.start_with_windows, &app.exe) {
        if app.error.is_none() {
            app.error = Some(err);
        }
    }
    if let Some(notice) = app.backend.take_notice() {
        app.status = Some(notice);
    }
    match update::take_result(&app.exe) {
        Ok(Some(result)) => {
            let (notice, is_error) = update::result_notice(&result);
            if is_error {
                app.error = Some(notice);
            } else {
                app.status = Some(notice);
            }
        }
        Ok(None) => {}
        Err(error) => app.error = Some(error),
    }

    let options = eframe::NativeOptions {
        renderer: eframe::Renderer::Glow,
        viewport: egui::ViewportBuilder::default()
            .with_title("S-EV Bộ gõ Tiếng Việt")
            .with_inner_size([920.0, 700.0])
            .with_icon(std::sync::Arc::new(egui::IconData {
                rgba: TRAY_ICON_V.to_vec(),
                width: TRAY_ICON_SIZE,
                height: TRAY_ICON_SIZE,
            }))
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
            let enabled = app.controller.config().enabled;
            let tray = create_tray(enabled).map_err(
                |err| -> Box<dyn std::error::Error + Send + Sync> {
                    Box::new(std::io::Error::other(err))
                },
            )?;
            app.tray = Some(tray);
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
        fn register(&mut self, _id: i32, hotkey: &Hotkey) -> Result<(), HotkeyError> {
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

        fn unregister(&mut self, _id: i32) {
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
        method_hotkeys: HotkeyController<FakeHotkeyApi>,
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
        let mut method_hotkeys = HotkeyController::new(FakeHotkeyApi::new(None).0);
        let mut backend = BackendManager::new(ops);
        apply_services(&mut hotkeys, &mut method_hotkeys, &mut backend, config).unwrap();
        Fixture {
            hotkeys,
            method_hotkeys,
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
        let mut method_hotkeys = HotkeyController::new(FakeHotkeyApi::new(None).0);
        let mut backend = BackendManager::new(ops);
        let config = Config {
            backend: Backend::Hook,
            toggle_hotkey: Some("Ctrl+Ctrl+V".into()),
            ..Default::default()
        };
        let diagnostic = apply_services_with_diagnostic(
            &mut hotkeys,
            &mut method_hotkeys,
            &mut backend,
            &config,
        )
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
        let mut method_hotkeys = HotkeyController::new(FakeHotkeyApi::new(None).0);
        let mut backend = BackendManager::new(ops);
        let config = Config {
            backend: Backend::Hook,
            toggle_hotkey: Some("Alt+F8".into()),
            ..Config::default()
        };
        let error =
            apply_services(&mut hotkeys, &mut method_hotkeys, &mut backend, &config).unwrap_err();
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
            &mut fixture.method_hotkeys,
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
            &mut fixture.method_hotkeys,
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
            &mut fixture.method_hotkeys,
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
            &mut fixture.method_hotkeys,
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
            &mut fixture.method_hotkeys,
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
            &mut fixture.method_hotkeys,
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
