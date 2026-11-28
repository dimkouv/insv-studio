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

/// Width of a slider's value box: fits "−180°", "150%" or "2.0 s".
const VALUE_WIDTH: f32 = 64.0;

/// A labelled slider row: the track and its value box take exactly the rest
/// of the row (see [`slider`]).
pub fn slider_row(
    ui: &mut egui::Ui,
    label: &str,
    about: &str,
    value: &mut f32,
    range: std::ops::RangeInclusive<f32>,
    suffix: &str,
    decimals: usize,
) -> egui::Response {
    row(ui, label, about, |ui| slider(ui, value, range, suffix, decimals).on_hover_text(about))
}

/// A slider filling the rest of the row, with its value (editable) in a box
/// at the end. Never wider than the space it's given: anything wider would
/// make the sidebar grow back after the user narrowed it.
fn slider(ui: &mut egui::Ui, value: &mut f32, range: std::ops::RangeInclusive<f32>, suffix: &str, decimals: usize) -> egui::Response {
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        let speed = (range.end() - range.start()) / 300.0;
        let height = ui.spacing().interact_size.y;
        let number = ui
            .add_sized([VALUE_WIDTH, height], egui::DragValue::new(value).range(range.clone()).suffix(suffix).fixed_decimals(decimals).speed(speed));
        ui.spacing_mut().slider_width = ui.available_width().max(0.0);
        let track = ui.add(egui::Slider::new(value, range).show_value(false));
        track.union(number)
    })
    .inner
}

/// Runs `add` in a column exactly as wide as the space left in `ui`; wider
/// content is clipped instead of widening `ui`. Panels remember the width of
/// their content, so without this one row a few points too wide would grow
/// the sidebar a little every frame, undoing the width the user gave it.
pub fn column<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let rect = ui.available_rect_before_wrap();
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(*ui.layout()));
    child.shrink_clip_rect(rect);
    let r = add(&mut child);
    let bottom = child.min_rect().bottom().max(rect.top());
    ui.advance_cursor_after_rect(egui::Rect::from_min_max(rect.min, egui::pos2(rect.right(), bottom)));
    r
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

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: egui::Vec2 = egui::vec2(1400.0, 860.0);

    /// Runs one frame of `ui_fn` on a headless context at time `t`.
    fn frame(ctx: &egui::Context, t: f64, events: Vec<egui::Event>, ui_fn: impl FnMut(&mut egui::Ui)) {
        let input =
            egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, SCREEN)), time: Some(t), events, ..Default::default() };
        let mut out = ctx.run_ui(input, ui_fn);
        out.textures_delta.clear();
    }

    #[test]
    fn slider_rows_fit_their_width() {
        let ctx = egui::Context::default();
        apply(&ctx);
        for width in [240.0, 280.0, 330.0, 517.0] {
            let mut widest = 0.0f32;
            frame(&ctx, 0.0, vec![], |ui| {
                let rect = egui::Rect::from_min_size(egui::pos2(10.0, 10.0), egui::vec2(width, 400.0));
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                for (mut v, range, suffix, decimals) in
                    [(-180.0, -180.0..=180.0, "°", 0), (150.0, 0.0..=150.0, "%", 0), (100.0, 0.0..=200.0, "%", 0), (2.0, 0.2..=2.0, " s", 1)]
                {
                    slider_row(&mut child, "Camera sound", "", &mut v, range, suffix, decimals);
                }
                widest = child.min_rect().width();
            });
            assert!(widest <= width + 0.01, "rows {widest} wide in a {width} wide sidebar");
        }
    }

    /// The sidebar as the editor shows it, with a row wider than it is.
    struct Sidebar {
        ctx: egui::Context,
        t: f64,
        width: f32,
    }

    impl Sidebar {
        fn frame(&mut self, events: Vec<egui::Event>) {
            self.t += 1.0 / 60.0;
            let mut width = 0.0;
            frame(&self.ctx, self.t, events, |ui| {
                let r = egui::Panel::right("sidebar").resizable(true).default_size(330.0).size_range(280.0..=520.0).show(ui, |ui| {
                    column(ui, |ui| {
                        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                            ui.allocate_exact_size(egui::vec2(ui.available_width() + 4.0, 20.0), egui::Sense::hover());
                        });
                    });
                });
                width = r.response.rect.width();
                egui::CentralPanel::default().show(ui, |_| {});
            });
            self.width = width;
        }
    }

    #[test]
    fn sidebar_keeps_the_width_it_is_dragged_to() {
        let mut s = Sidebar { ctx: egui::Context::default(), t: 0.0, width: 0.0 };
        for _ in 0..30 {
            s.frame(vec![]);
        }
        assert_eq!(s.width, 330.0, "wider content doesn't grow it");
        let edge = egui::pos2(SCREEN.x - s.width + 2.0, 400.0);
        let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        s.frame(vec![egui::Event::PointerMoved(edge)]);
        s.frame(vec![button(edge, true)]);
        for i in 1..=10 {
            s.frame(vec![egui::Event::PointerMoved(edge + egui::vec2(-12.0 * i as f32, 0.0))]);
        }
        let release = edge + egui::vec2(-120.0, 0.0);
        s.frame(vec![button(release, false)]);
        let dragged = s.width;
        assert!((dragged - (SCREEN.x - release.x)).abs() < 1.0, "dragged to {dragged}");
        for _ in 0..60 {
            s.frame(vec![]);
        }
        assert_eq!(s.width, dragged, "stays where it was dragged");
    }
}
