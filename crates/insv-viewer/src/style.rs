//! The app's design system: palette, typography (Inter), widget styling and
//! the small building blocks the screens are made of (sections, rows,
//! segmented controls, cards, primary buttons).

use eframe::egui::{self, Color32, CornerRadius, FontFamily, FontId, Margin, Stroke, TextStyle};

/// Window background (behind the video).
pub const BG: Color32 = Color32::from_rgb(12, 12, 17);
/// Panels (header, sidebar, timeline).
pub const PANEL: Color32 = Color32::from_rgb(21, 20, 28);
/// Raised surfaces: inputs, buttons, cards.
pub const RAISED: Color32 = Color32::from_rgb(33, 31, 43);
pub const HOVER: Color32 = Color32::from_rgb(44, 41, 57);
pub const ACTIVE: Color32 = Color32::from_rgb(55, 51, 71);
pub const BORDER: Color32 = Color32::from_rgb(40, 37, 52);
pub const TEXT: Color32 = Color32::from_rgb(233, 231, 240);
pub const TEXT_WEAK: Color32 = Color32::from_rgb(150, 146, 168);
pub const TEXT_FAINT: Color32 = Color32::from_rgb(106, 102, 124);
/// Primary actions, selection, the playhead.
pub const ACCENT: Color32 = Color32::from_rgb(124, 92, 246);
pub const ACCENT_HOVER: Color32 = Color32::from_rgb(146, 120, 250);
/// Segments on the timelines.
pub const SEGMENT: Color32 = Color32::from_rgb(56, 189, 248);
pub const WARN: Color32 = Color32::from_rgb(255, 184, 76);
pub const DANGER: Color32 = Color32::from_rgb(240, 96, 96);
pub const SUCCESS: Color32 = Color32::from_rgb(88, 200, 128);

/// Width of the label column in the sidebar.
pub const LABEL_WIDTH: f32 = 96.0;
const RADIUS: u8 = 6;

/// The semibold weight of the UI font.
pub fn strong_family() -> FontFamily {
    FontFamily::Name("strong".into())
}

pub fn apply(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert("inter".into(), egui::FontData::from_static(include_bytes!("../fonts/Inter-Regular.ttf")).into());
    fonts.font_data.insert("inter-semibold".into(), egui::FontData::from_static(include_bytes!("../fonts/Inter-SemiBold.ttf")).into());
    let proportional = fonts.families.entry(FontFamily::Proportional).or_default();
    proportional.insert(0, "inter".into());
    // Semibold, then the same fallbacks (symbols, emoji) as regular text.
    let mut strong = vec!["inter-semibold".to_string()];
    strong.extend(fonts.families[&FontFamily::Proportional].iter().skip(1).cloned());
    fonts.families.insert(strong_family(), strong);
    ctx.set_fonts(fonts);

    ctx.set_theme(egui::Theme::Dark);
    ctx.all_styles_mut(|style| {
        style.text_styles = [
            (TextStyle::Small, FontId::new(11.5, FontFamily::Proportional)),
            (TextStyle::Body, FontId::new(13.5, FontFamily::Proportional)),
            (TextStyle::Button, FontId::new(13.5, FontFamily::Proportional)),
            (TextStyle::Heading, FontId::new(20.0, strong_family())),
            (TextStyle::Monospace, FontId::new(12.5, FontFamily::Monospace)),
        ]
        .into();

        let s = &mut style.spacing;
        s.item_spacing = egui::vec2(8.0, 7.0);
        s.button_padding = egui::vec2(12.0, 5.0);
        s.interact_size.y = 28.0;
        s.combo_width = 140.0;
        s.window_margin = Margin::same(16);
        s.menu_margin = Margin::same(6);
        s.indent = 0.0;
        s.slider_rail_height = 4.0;
        s.icon_spacing = 6.0;

        let v = &mut style.visuals;
        v.dark_mode = true;
        v.panel_fill = PANEL;
        v.window_fill = PANEL;
        v.extreme_bg_color = BG;
        v.faint_bg_color = Color32::from_rgb(26, 25, 35);
        v.code_bg_color = RAISED;
        v.window_stroke = Stroke::new(1.0, BORDER);
        v.window_corner_radius = CornerRadius::same(10);
        v.menu_corner_radius = CornerRadius::same(8);
        v.window_shadow = egui::Shadow { offset: [0, 8], blur: 28, spread: 0, color: Color32::from_black_alpha(140) };
        v.popup_shadow = egui::Shadow { offset: [0, 6], blur: 18, spread: 0, color: Color32::from_black_alpha(120) };
        v.selection.bg_fill = ACCENT;
        v.selection.stroke = Stroke::new(1.0, Color32::WHITE);
        v.hyperlink_color = ACCENT_HOVER;
        v.warn_fg_color = WARN;
        v.error_fg_color = DANGER;
        v.override_text_color = None;
        v.slider_trailing_fill = true;
        v.handle_shape = egui::style::HandleShape::Circle;
        v.collapsing_header_frame = false;
        v.indent_has_left_vline = false;

        let w = &mut v.widgets;
        let radius = CornerRadius::same(RADIUS);
        w.noninteractive.bg_fill = PANEL;
        w.noninteractive.weak_bg_fill = PANEL;
        w.noninteractive.bg_stroke = Stroke::new(1.0, BORDER);
        w.noninteractive.fg_stroke = Stroke::new(1.0, TEXT_WEAK);
        w.noninteractive.corner_radius = radius;
        for (state, fill, text) in [
            (&mut w.inactive, RAISED, TEXT),
            (&mut w.hovered, HOVER, Color32::WHITE),
            (&mut w.active, ACTIVE, Color32::WHITE),
            (&mut w.open, HOVER, Color32::WHITE),
        ] {
            state.bg_fill = fill;
            state.weak_bg_fill = fill;
            state.bg_stroke = Stroke::NONE;
            state.fg_stroke = Stroke::new(1.5, text);
            state.corner_radius = radius;
            state.expansion = 0.0;
        }
        w.hovered.bg_stroke = Stroke::new(1.0, Color32::from_rgb(64, 59, 82));
    });
}

/// Text in the semibold weight.
pub fn strong(text: impl Into<String>) -> egui::RichText {
    egui::RichText::new(text).family(strong_family())
}

/// A filled accent button for the screen's main action.
pub fn primary_button(text: &str) -> egui::Button<'_> {
    egui::Button::new(strong(text).color(Color32::WHITE)).fill(ACCENT).min_size(egui::vec2(104.0, 32.0)).corner_radius(CornerRadius::same(RADIUS))
}

/// A sidebar section: an uppercase caption and its contents.
pub fn section<R>(ui: &mut egui::Ui, title: &str, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    ui.add_space(6.0);
    ui.label(egui::RichText::new(title.to_uppercase()).size(11.0).color(TEXT_FAINT).family(strong_family()).extra_letter_spacing(0.8));
    ui.add_space(2.0);
    let r = add(ui);
    ui.add_space(10.0);
    let rect = ui.available_rect_before_wrap();
    ui.painter().hline(rect.x_range(), rect.top() - 4.0, Stroke::new(1.0, BORDER));
    ui.add_space(4.0);
    r
}

/// A rounded raised surface.
pub fn card() -> egui::Frame {
    egui::Frame::new()
        .fill(Color32::from_rgb(26, 25, 35))
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(12))
}

/// `label` in a fixed-width column, then `add` with the rest of the row.
pub fn row<R>(ui: &mut egui::Ui, label: &str, about: &str, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    ui.horizontal(|ui| {
        let height = ui.spacing().interact_size.y;
        ui.allocate_ui_with_layout(egui::vec2(LABEL_WIDTH, height), egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.set_min_width(LABEL_WIDTH);
            ui.label(egui::RichText::new(label).color(TEXT_WEAK)).on_hover_text(about);
        });
        add(ui)
    })
    .inner
}

/// A row with a dropdown filling the remaining width. The closed dropdown's
/// tooltip describes the current choice.
pub fn combo_row<T: PartialEq + Copy>(
    ui: &mut egui::Ui,
    id: &str,
    label: &str,
    about: &str,
    current: &mut T,
    options: &[(T, &str, &str)],
) -> egui::Response {
    row(ui, label, about, |ui| {
        let (name, tip) = options.iter().find(|o| o.0 == *current).map_or(("", about), |o| (o.1, o.2));
        egui::ComboBox::from_id_salt(id)
            .width(ui.available_width())
            .selected_text(name)
            .show_ui(ui, |ui| {
                for &(value, name, tip) in options {
                    ui.selectable_value(current, value, name).on_hover_text(tip);
                }
            })
            .response
            .on_hover_text(tip)
    })
}

/// Equal-width toggle buttons for a few exclusive choices, filling the row,
/// drawn as one rounded control.
pub fn segmented<T: PartialEq + Copy>(ui: &mut egui::Ui, current: &mut T, options: &[(T, &str, &str)]) -> bool {
    segmented_sized(ui, ui.available_width(), current, options)
}

/// [`segmented`] with a given width.
pub fn segmented_sized<T: PartialEq + Copy>(ui: &mut egui::Ui, width: f32, current: &mut T, options: &[(T, &str, &str)]) -> bool {
    let mut changed = false;
    let height = ui.spacing().interact_size.y;
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::same(RADIUS), RAISED);
    let n = options.len() as f32;
    let cell_width = (rect.width() - 4.0) / n;
    for (i, &(value, name, tip)) in options.iter().enumerate() {
        let cell = egui::Rect::from_min_size(rect.min + egui::vec2(2.0 + i as f32 * cell_width, 2.0), egui::vec2(cell_width, height - 4.0));
        let response = ui.interact(cell, ui.scope_id().with(("segmented", i, name)), egui::Sense::click()).on_hover_text(tip);
        let selected = *current == value;
        if selected {
            ui.painter().rect_filled(cell, CornerRadius::same(RADIUS - 1), ACCENT);
        } else if response.hovered() {
            ui.painter().rect_filled(cell, CornerRadius::same(RADIUS - 1), HOVER);
        }
        let color = if selected {
            Color32::WHITE
        } else if response.hovered() {
            TEXT
        } else {
            TEXT_WEAK
        };
        let font = if selected { FontId::new(13.0, strong_family()) } else { FontId::proportional(13.0) };
        ui.painter().text(cell.center(), egui::Align2::CENTER_CENTER, name, font, color);
        if response.clicked() && !selected {
            *current = value;
            changed = true;
        }
    }
    changed
}

/// A slider row whose track fills the remaining width.
pub fn slider_row(ui: &mut egui::Ui, label: &str, about: &str, slider: egui::Slider<'_>) -> egui::Response {
    row(ui, label, about, |ui| {
        ui.spacing_mut().slider_width = (ui.available_width() - 64.0).max(60.0);
        ui.add(slider).on_hover_text(about)
    })
}

/// Seconds as m:ss.cc (or h:mm:ss for long clips).
pub fn timecode(seconds: f64) -> String {
    let s = seconds.max(0.0);
    if s >= 3600.0 {
        format!("{}:{:02}:{:02}", (s / 3600.0) as u32, (s / 60.0) as u32 % 60, s as u32 % 60)
    } else {
        format!("{}:{:05.2}", (s / 60.0) as u32, s % 60.0)
    }
}
