//! Painted vector icons, crisp at any scale and independent of which glyphs
//! the fonts contain.

use eframe::egui::{self, Color32, Pos2, Rect, Sense, Shape, Stroke};

use crate::style;

#[derive(Clone, Copy, PartialEq)]
pub enum Icon {
    Play,
    Pause,
    /// Back to the start.
    ToStart,
    StepBack,
    StepForward,
    Trash,
    Close,
    Undo,
    Redo,
    Folder,
    Sidebar,
    Music,
    Keyboard,
    Info,
    Film,
    Camera,
    /// Add a keyframe: a diamond with a plus.
    KeyframeAdd,
    /// Remove the keyframe here: a filled diamond with a minus.
    KeyframeRemove,
    /// Go to the previous / next keyframe.
    KeyframePrev,
    KeyframeNext,
}

/// Draws `icon` into `rect` (a square) in `color`.
pub fn paint(painter: &egui::Painter, rect: Rect, icon: Icon, color: Color32) {
    let at = |x: f32, y: f32| Pos2::new(egui::lerp(rect.x_range(), x), egui::lerp(rect.y_range(), y));
    let w = (rect.width() / 12.0).clamp(1.2, 2.2);
    let stroke = Stroke::new(w, color);
    let triangle = |x0: f32, x1: f32| Shape::convex_polygon(vec![at(x0, 0.1), at(x1, 0.5), at(x0, 0.9)], color, Stroke::NONE);
    match icon {
        Icon::Play => {
            painter.add(Shape::convex_polygon(vec![at(0.2, 0.05), at(0.95, 0.5), at(0.2, 0.95)], color, Stroke::NONE));
        }
        Icon::Pause => {
            for x in [0.18, 0.6] {
                painter.rect_filled(Rect::from_min_max(at(x, 0.08), at(x + 0.24, 0.92)), 1.5, color);
            }
        }
        Icon::ToStart => {
            painter.rect_filled(Rect::from_min_max(at(0.1, 0.12), at(0.24, 0.88)), 1.0, color);
            painter.add(Shape::convex_polygon(vec![at(0.92, 0.1), at(0.92, 0.9), at(0.28, 0.5)], color, Stroke::NONE));
        }
        Icon::StepBack => {
            painter.add(Shape::convex_polygon(vec![at(0.62, 0.15), at(0.62, 0.85), at(0.2, 0.5)], color, Stroke::NONE));
            painter.rect_filled(Rect::from_min_max(at(0.68, 0.15), at(0.8, 0.85)), 1.0, color);
        }
        Icon::StepForward => {
            painter.add(triangle(0.38, 0.8));
            painter.rect_filled(Rect::from_min_max(at(0.2, 0.15), at(0.32, 0.85)), 1.0, color);
        }
        Icon::Trash => {
            painter.line_segment([at(0.08, 0.2), at(0.92, 0.2)], stroke);
            painter.line(vec![at(0.36, 0.2), at(0.36, 0.06), at(0.64, 0.06), at(0.64, 0.2)], stroke);
            painter.line(vec![at(0.18, 0.3), at(0.24, 0.95), at(0.76, 0.95), at(0.82, 0.3)], stroke);
            for x in [0.42, 0.58] {
                painter.line_segment([at(x, 0.42), at(x, 0.82)], stroke);
            }
        }
        Icon::Close => {
            painter.line_segment([at(0.18, 0.18), at(0.82, 0.82)], stroke);
            painter.line_segment([at(0.82, 0.18), at(0.18, 0.82)], stroke);
        }
        Icon::Undo | Icon::Redo => {
            let flip = |p: Pos2| if icon == Icon::Redo { Pos2::new(rect.left() + rect.right() - p.x, p.y) } else { p };
            let arc: Vec<Pos2> = (0..=12)
                .map(|i| {
                    let a = std::f32::consts::PI * (1.0 - i as f32 / 12.0);
                    flip(at(0.55 + 0.32 * a.cos(), 0.62 - 0.3 * a.sin()))
                })
                .collect();
            painter.line(arc, stroke);
            painter.line(vec![flip(at(0.08, 0.45)), flip(at(0.23, 0.64)), flip(at(0.42, 0.5))], stroke);
            painter.line_segment([flip(at(0.87, 0.62)), flip(at(0.87, 0.85))], stroke);
        }
        Icon::Folder => {
            painter.line(vec![at(0.08, 0.85), at(0.08, 0.18), at(0.38, 0.18), at(0.48, 0.3), at(0.92, 0.3), at(0.92, 0.85), at(0.08, 0.85)], stroke);
            painter.line_segment([at(0.08, 0.42), at(0.92, 0.42)], stroke);
        }
        Icon::Sidebar => {
            let r = Rect::from_min_max(at(0.06, 0.14), at(0.94, 0.86));
            painter.rect_stroke(r, 2.0, stroke, egui::StrokeKind::Middle);
            painter.line_segment([at(0.64, 0.14), at(0.64, 0.86)], stroke);
            painter.rect_filled(Rect::from_min_max(at(0.64, 0.14), at(0.94, 0.86)), 0.0, color.gamma_multiply(0.45));
        }
        Icon::Music => {
            painter.line(vec![at(0.36, 0.78), at(0.36, 0.12), at(0.86, 0.04), at(0.86, 0.66)], stroke);
            painter.circle_filled(at(0.26, 0.8), rect.width() * 0.13, color);
            painter.circle_filled(at(0.76, 0.7), rect.width() * 0.13, color);
        }
        Icon::Keyboard => {
            painter.rect_stroke(Rect::from_min_max(at(0.04, 0.22), at(0.96, 0.8)), 2.0, stroke, egui::StrokeKind::Middle);
            for (y, xs) in [(0.4, [0.2, 0.4, 0.6, 0.8].as_slice()), (0.55, [0.3, 0.5, 0.7].as_slice())] {
                for &x in xs {
                    painter.circle_filled(at(x, y), w * 0.75, color);
                }
            }
            painter.line_segment([at(0.3, 0.68), at(0.7, 0.68)], stroke);
        }
        Icon::Info => {
            painter.circle_stroke(at(0.5, 0.5), rect.width() * 0.42, stroke);
            painter.circle_filled(at(0.5, 0.3), w * 0.9, color);
            painter.line_segment([at(0.5, 0.44), at(0.5, 0.74)], stroke);
        }
        Icon::KeyframeAdd | Icon::KeyframeRemove => {
            let pts = vec![at(0.5, 0.04), at(0.96, 0.5), at(0.5, 0.96), at(0.04, 0.5)];
            if icon == Icon::KeyframeAdd {
                painter.add(Shape::closed_line(pts, stroke));
                painter.line_segment([at(0.5, 0.3), at(0.5, 0.7)], stroke);
            } else {
                painter.add(Shape::convex_polygon(pts, color, Stroke::NONE));
            }
            let inner = if icon == Icon::KeyframeAdd { color } else { style::PANEL };
            painter.line_segment([at(0.3, 0.5), at(0.7, 0.5)], Stroke::new(w, inner));
        }
        Icon::KeyframePrev | Icon::KeyframeNext => {
            let flip = |p: Pos2| if icon == Icon::KeyframeNext { Pos2::new(rect.left() + rect.right() - p.x, p.y) } else { p };
            painter.add(Shape::convex_polygon(vec![flip(at(0.04, 0.5)), flip(at(0.36, 0.2)), flip(at(0.36, 0.8))], color, Stroke::NONE));
            let diamond = vec![flip(at(0.7, 0.2)), flip(at(1.0, 0.5)), flip(at(0.7, 0.8)), flip(at(0.4, 0.5))];
            painter.add(Shape::closed_line(diamond, stroke));
        }
        Icon::Camera => {
            let body = Rect::from_min_max(at(0.06, 0.3), at(0.94, 0.86));
            painter.rect_stroke(body, 2.0, stroke, egui::StrokeKind::Middle);
            painter.line(vec![at(0.32, 0.3), at(0.4, 0.14), at(0.6, 0.14), at(0.68, 0.3)], stroke);
            painter.circle_stroke(at(0.5, 0.58), rect.width() * 0.17, stroke);
        }
        Icon::Film => {
            let r = Rect::from_min_max(at(0.1, 0.12), at(0.9, 0.88));
            painter.rect_stroke(r, 2.0, stroke, egui::StrokeKind::Middle);
            for y in [0.25, 0.42, 0.58, 0.75] {
                painter.circle_filled(at(0.22, y), w * 0.6, color);
                painter.circle_filled(at(0.78, y), w * 0.6, color);
            }
        }
    }
}

/// A borderless icon button that lights up on hover. `size` is the icon's.
pub fn button(ui: &mut egui::Ui, icon: Icon, size: f32) -> egui::Response {
    let pad = 6.0;
    let (rect, response) = ui.allocate_exact_size(egui::vec2(size + 2.0 * pad, size + 2.0 * pad), Sense::click());
    if ui.is_rect_visible(rect) {
        let enabled = ui.is_enabled();
        let fill = if !enabled {
            Color32::TRANSPARENT
        } else if response.is_pointer_button_down_on() {
            style::ACTIVE
        } else if response.hovered() {
            style::HOVER
        } else {
            Color32::TRANSPARENT
        };
        ui.painter().rect_filled(rect, 6.0, fill);
        let color = if !enabled {
            style::TEXT_FAINT.gamma_multiply(0.6)
        } else if response.hovered() {
            Color32::WHITE
        } else {
            style::TEXT_WEAK
        };
        paint(ui.painter(), Rect::from_center_size(rect.center(), egui::vec2(size, size)), icon, color);
    }
    response
}

/// A button with an icon and a label, filled with the accent colour when
/// `active`. Shows just the icon when the label doesn't fit in `ui`.
pub fn labeled_button(ui: &mut egui::Ui, icon: Icon, text: &str, active: bool) -> egui::Response {
    let icon_size = 14.0;
    let font = egui::FontId::proportional(13.0);
    let text_width = ui.painter().layout_no_wrap(text.to_owned(), font.clone(), Color32::WHITE).size().x;
    // Leaves room for what follows on the row (the next button, the frame number).
    let with_text = text_width + icon_size + 30.0 <= ui.available_width() - 170.0;
    let width = if with_text { text_width + icon_size + 30.0 } else { icon_size + 16.0 };
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, 28.0), Sense::click());
    if ui.is_rect_visible(rect) {
        let enabled = ui.is_enabled();
        let fill = match (active, enabled, response.hovered()) {
            (_, false, _) => style::RAISED.gamma_multiply(0.6),
            (true, _, true) => style::ACCENT_HOVER,
            (true, _, false) => style::ACCENT,
            (false, _, true) => style::HOVER,
            (false, _, false) => style::RAISED,
        };
        ui.painter().rect_filled(rect, 6.0, fill);
        let color = if !enabled {
            style::TEXT_FAINT
        } else if active || response.hovered() {
            Color32::WHITE
        } else {
            style::TEXT
        };
        let icon_rect = Rect::from_center_size(egui::pos2(rect.left() + 8.0 + icon_size / 2.0, rect.center().y), egui::vec2(icon_size, icon_size));
        paint(ui.painter(), icon_rect, icon, color);
        if with_text {
            let galley = ui.painter().layout_no_wrap(text.to_owned(), font, color);
            ui.painter().galley(egui::pos2(icon_rect.right() + 7.0, rect.center().y - galley.size().y / 2.0), galley, color);
        }
    }
    response
}

/// A round filled button (the main play button).
pub fn round_button(ui: &mut egui::Ui, icon: Icon, diameter: f32) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(diameter, diameter), Sense::click());
    if ui.is_rect_visible(rect) {
        let fill = if !ui.is_enabled() {
            style::RAISED
        } else if response.hovered() {
            style::ACCENT_HOVER
        } else {
            style::ACCENT
        };
        ui.painter().circle_filled(rect.center(), diameter / 2.0, fill);
        let inner = diameter * 0.38;
        // Optical centring: a play triangle sits slightly right.
        let shift = if icon == Icon::Play { egui::vec2(diameter * 0.04, 0.0) } else { egui::Vec2::ZERO };
        paint(ui.painter(), Rect::from_center_size(rect.center() + shift, egui::vec2(inner, inner)), icon, Color32::WHITE);
    }
    response
}
