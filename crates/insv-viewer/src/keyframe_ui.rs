//! Keyframes in the editor: the buttons next to the transport, the diamonds
//! on the clip and sequence timelines (click to go there, drag to retime,
//! right-click for options), the sidebar's Keyframes section and the note
//! over the view saying what changing it does.

use eframe::egui::{self, Color32, Sense, Stroke};
use insv_export::{Ease, Keyframes};
use insv_render::{Projection, View};

use crate::{
    Mode, Viewer,
    icons::{self, Icon},
    keys, style,
};

/// Keyframe diamonds on the timelines.
const KEYFRAME: Color32 = Color32::from_rgb(255, 196, 92);
/// How close to a diamond the pointer must be to grab it.
const GRAB_PX: f32 = 7.0;

/// The timelines keyframes show on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lane {
    /// The whole recording.
    Clip,
    /// The segments joined: keyframes inside them.
    Sequence,
}

/// Keyframe interactions in progress on the timelines.
#[derive(Default)]
pub struct KeyState {
    /// Dragging keyframe `index` on a lane, grabbed `offset` points right of its centre.
    drag: Option<(Lane, usize, f32)>,
    /// The keyframe whose menu is open, and on which lane.
    menu: Option<(Lane, usize)>,
}

/// Where a lane shows keyframes.
pub struct Placement<'a> {
    pub lane: Lane,
    /// Where diamonds can be grabbed.
    pub rect: egui::Rect,
    /// The x of source frame `frame` on the lane, if the lane shows it.
    pub x: &'a dyn Fn(usize) -> Option<f32>,
    /// The source frame at `x`.
    pub frame: &'a dyn Fn(f32) -> usize,
}

/// Maps source frames to x positions on the clip timeline.
#[derive(Clone, Copy)]
pub struct TrackScale {
    pub left: f32,
    pub width: f32,
    /// The last frame of the recording.
    pub last: usize,
}

impl TrackScale {
    pub fn x(&self, frame: f64) -> f32 {
        self.left + (frame / self.last.max(1) as f64) as f32 * self.width
    }

    pub fn frame(&self, x: f32) -> usize {
        (((x - self.left) / self.width).clamp(0.0, 1.0) * self.last as f32).round() as usize
    }
}

const EASES: [(Ease, &str, &str); 3] = [
    (Ease::Smooth, "Smooth", "Eases out of this keyframe and into the next. Keyframes in between that carry the move on don't stop it."),
    (Ease::Linear, "Linear", "Moves to the next keyframe at a constant speed, e.g. for a steady pan."),
    (Ease::Hold, "Hold", "Keeps this view until the next keyframe, then cuts to it."),
];

/// "Normal · 95°", "Planet · 250°", "Depth 40% · 140°".
fn describe(view: &View) -> String {
    let look = match view.depth {
        d if d <= 0.005 => "Normal".to_string(),
        d if d >= 0.995 => "Planet".to_string(),
        d => format!("Depth {:.0}%", d * 100.0),
    };
    format!("{look} · {:.0}°", view.fov)
}

/// A keyframe diamond of half-height `r` at `center`.
fn diamond(painter: &egui::Painter, center: egui::Pos2, r: f32, fill: Color32, stroke: Stroke) {
    let pts = vec![center + egui::vec2(0.0, -r), center + egui::vec2(r, 0.0), center + egui::vec2(0.0, r), center + egui::vec2(-r, 0.0)];
    painter.add(egui::Shape::convex_polygon(pts, fill, stroke));
}

/// The diamonds' look: the keyframe the playhead is on stands out.
fn paint_keyframe(painter: &egui::Painter, center: egui::Pos2, r: f32, current: bool, hovered: bool) {
    let r = if hovered { r + 1.5 } else { r };
    if current {
        diamond(painter, center, r + 1.0, Color32::WHITE, Stroke::new(2.0, style::ACCENT));
    } else {
        diamond(painter, center, r, KEYFRAME, Stroke::new(1.5, style::BG));
    }
}

/// Lines between keyframes where the view moves (not across holds).
fn paint_moves(painter: &egui::Painter, keyframes: &Keyframes, y: f32, x: impl Fn(usize) -> Option<f32>) {
    for pair in keyframes.windows(2) {
        if pair[0].ease == Ease::Hold {
            continue;
        }
        if let (Some(a), Some(b)) = (x(pair[0].frame), x(pair[1].frame)) {
            painter.hline(a..=b, y, Stroke::new(2.0, KEYFRAME.gamma_multiply(0.55)));
        }
    }
}

impl Viewer {
    /// Previous keyframe, add / remove the keyframe here, next keyframe.
    pub(crate) fn keyframe_controls(&mut self, ui: &mut egui::Ui) {
        let k = &self.edit.project.keyframes;
        let frame = self.current_index();
        let (before, after, here, count) = (k.before(frame), k.after(frame), k.index_at(frame), k.len());
        let equirect = self.view.projection == Projection::Equirect;
        ui.add_enabled_ui(before.is_some(), |ui| {
            if icons::button(ui, Icon::KeyframePrev, 15.0).on_hover_text(keys("Previous keyframe (⇧←)")).clicked() {
                self.step_keyframe(-1);
            }
        });
        let (icon, text, tip) = match here {
            Some(i) => (
                Icon::KeyframeRemove,
                "Remove keyframe",
                format!("The playhead is on keyframe {} of {count}; changes to the view are saved in it. Click to remove it. (⇧K)", i + 1),
            ),
            None => (
                Icon::KeyframeAdd,
                "Add keyframe",
                "Pin the current view to this moment. Add another keyframe later with a different view, and playback and exports move smoothly from one to the other. (K)"
                    .to_string(),
            ),
        };
        let r = ui
            .add_enabled_ui(!equirect, |ui| icons::labeled_button(ui, icon, text, here.is_some()))
            .inner
            .on_hover_text(keys(&tip))
            .on_disabled_hover_text("Keyframes frame the exported video: switch to the Normal or Planet view to set them.");
        if r.clicked() {
            match here {
                Some(i) => self.remove_keyframe(i),
                None => self.add_keyframe(),
            }
        }
        ui.add_enabled_ui(after.is_some(), |ui| {
            if icons::button(ui, Icon::KeyframeNext, 15.0).on_hover_text(keys("Next keyframe (⇧→)")).clicked() {
                self.step_keyframe(1);
            }
        });
    }

    /// The keyframe whose diamond on the lane is under `pos`.
    fn keyframe_near(&self, pos: egui::Pos2, at: &Placement<'_>) -> Option<usize> {
        if !at.rect.contains(pos) {
            return None;
        }
        self.edit
            .project
            .keyframes
            .iter()
            .enumerate()
            .filter_map(|(i, k)| Some((i, ((at.x)(k.frame)? - pos.x).abs())))
            .filter(|&(_, d)| d <= GRAB_PX)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(i, _)| i)
    }

    /// Shows source frame `frame` on `lane`'s timeline: the clip's, or the
    /// sequence's when it's part of it.
    fn show_on(&mut self, lane: Lane, frame: usize, quick: bool) {
        self.set_playing(false);
        self.refresh_layout();
        match (lane, self.layout.1.output_of(frame)) {
            (Lane::Sequence, Some(out)) => {
                self.set_mode(Mode::Sequence);
                self.seek_sequence(out as f64);
            }
            _ => {
                self.set_mode(Mode::Clip);
                // While dragging, jump between quick-to-decode frames.
                let track = self.file.video_tracks().next().unwrap();
                self.seek(if quick { track.keyframe_before(frame) } else { frame });
                self.clock = frame as f64;
            }
        }
    }

    /// Keyframe clicks, drags and menus on a timeline lane. Returns whether
    /// the pointer is busy with a keyframe (so the lane leaves it alone).
    pub(crate) fn keyframe_input(&mut self, ui: &egui::Ui, response: &egui::Response, at: &Placement<'_>) -> bool {
        let press = ui.input(|i| i.pointer.press_origin());
        let hovered = response.hover_pos().and_then(|p| self.keyframe_near(p, at));
        if response.drag_started()
            && let Some(index) = press.and_then(|p| self.keyframe_near(p, at))
        {
            let offset = press.map_or(0.0, |p| p.x) - (at.x)(self.edit.project.keyframes[index].frame).unwrap_or(0.0);
            self.end_key_edit();
            self.edit.begin_gesture();
            self.keys.drag = Some((at.lane, index, offset));
        }
        match self.keys.drag {
            Some((lane, index, offset)) if lane == at.lane => {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                if let Some(p) = response.interact_pointer_pos()
                    && index < self.edit.project.keyframes.len()
                {
                    let target = (at.frame)(p.x - offset);
                    self.edit.live(|p| {
                        p.keyframes.move_to(index, target);
                    });
                    let frame = self.edit.project.keyframes[index].frame;
                    self.show_on(at.lane, frame, true);
                }
                if response.drag_stopped() {
                    self.edit.end_gesture();
                    self.keys.drag = None;
                    if let Some(k) = self.edit.project.keyframes.get(index) {
                        let frame = k.frame;
                        self.show_on(at.lane, frame, false);
                    }
                }
                return true;
            }
            Some(_) => return false,
            // Some other drag (scrubbing, a cut, a slip) passing over a diamond.
            None if response.dragged() || response.drag_stopped() => return false,
            None => {}
        }
        if let Some(i) = hovered {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            let k = self.edit.project.keyframes[i];
            let ease = EASES.iter().find(|e| e.0 == k.ease).map_or("", |e| e.1);
            response.clone().on_hover_text_at_pointer(format!(
                "Keyframe {} · {} · {}\n{} to the next\nClick to go there, drag to move it in time, right-click for options.",
                i + 1,
                style::timecode(k.frame as f64 / self.fps),
                describe(&k.view),
                ease
            ));
            if response.clicked() {
                self.show_on(at.lane, k.frame, false);
            }
        }
        if response.secondary_clicked()
            && let Some(i) = response.interact_pointer_pos().and_then(|p| self.keyframe_near(p, at))
        {
            self.keys.menu = Some((at.lane, i));
        }
        if let Some((lane, index)) = self.keys.menu
            && lane == at.lane
        {
            let menu = response.context_menu(|ui| self.keyframe_menu(ui, index));
            if menu.is_none() || index >= self.edit.project.keyframes.len() {
                self.keys.menu = None;
            }
        }
        hovered.is_some()
    }

    /// Right-click menu of keyframe `index`.
    fn keyframe_menu(&mut self, ui: &mut egui::Ui, index: usize) {
        let Some(k) = self.edit.project.keyframes.get(index).copied() else { return };
        ui.label(style::strong(format!("Keyframe {} · {}", index + 1, style::timecode(k.frame as f64 / self.fps))));
        let last = index + 1 == self.edit.project.keyframes.len();
        ui.add_enabled_ui(!last, |ui| {
            for (ease, name, about) in EASES {
                if ui.radio(k.ease == ease, name).on_hover_text(about).clicked() {
                    self.end_key_edit();
                    self.edit.change(|p| p.keyframes.set_ease(index, ease));
                    ui.close();
                }
            }
        })
        .response
        .on_disabled_hover_text("The last keyframe's view stays to the end.");
        ui.separator();
        if ui.button("Go to keyframe").clicked() {
            self.go_to_frame(k.frame);
            ui.close();
        }
        if ui.button("Remove keyframe").clicked() {
            self.remove_keyframe(index);
            ui.close();
        }
    }

    /// A lane's keyframes: diamonds at height `y`, joined where the view moves.
    pub(crate) fn paint_keyframes(&self, painter: &egui::Painter, response: &egui::Response, at: &Placement<'_>, y: f32, size: f32) {
        let keyframes = &self.edit.project.keyframes;
        if keyframes.is_empty() {
            return;
        }
        let hovered = match self.keys.drag {
            Some((lane, i, _)) if lane == at.lane => Some(i),
            _ => response.hover_pos().and_then(|p| self.keyframe_near(p, at)),
        };
        let current = self.current_keyframe();
        paint_moves(painter, keyframes, y, at.x);
        for (i, k) in keyframes.iter().enumerate() {
            if let Some(x) = (at.x)(k.frame) {
                paint_keyframe(painter, egui::pos2(x, y), size, current == Some(i), hovered == Some(i));
            }
        }
    }

    /// The sidebar's Keyframes section.
    pub(crate) fn keyframes_section(&mut self, ui: &mut egui::Ui) {
        let equirect = self.view.projection == Projection::Equirect;
        let keyframes = self.edit.project.keyframes.clone();
        let current = self.current_keyframe();
        if keyframes.is_empty() {
            ui.label(
                egui::RichText::new(
                    "Animate the framing: go to a moment, frame the shot and add a keyframe. Add another later with a different direction, zoom, depth or tilt, and the view moves smoothly between them in playback and exports.",
                )
                .color(style::TEXT_WEAK),
            );
        }
        let mut go = None;
        let mut remove = None;
        let mut ease = None;
        for (i, k) in keyframes.iter().enumerate() {
            let here = current == Some(i);
            egui::Frame::new()
                .fill(if here { style::ACCENT.gamma_multiply(0.22) } else { style::RAISED })
                .corner_radius(egui::CornerRadius::same(6))
                .inner_margin(egui::Margin::symmetric(6, 3))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let row = ui.horizontal(|ui| {
                        let (rect, _) = ui.allocate_exact_size(egui::vec2(16.0, 22.0), Sense::hover());
                        paint_keyframe(ui.painter(), rect.center(), 5.5, here, false);
                        ui.label(style::strong(format!("{}", i + 1)).color(if here { Color32::WHITE } else { KEYFRAME }));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let trash = icons::button(ui, Icon::Trash, 13.0).on_hover_text("Remove this keyframe.");
                            if trash.clicked() {
                                remove = Some(i);
                            }
                            ui.add(egui::Label::new(egui::RichText::new(describe(&k.view)).color(style::TEXT_WEAK)).truncate());
                            ui.add(egui::Label::new(egui::RichText::new(style::timecode(k.frame as f64 / self.fps)).monospace()).truncate());
                            trash.rect.left()
                        })
                        .inner
                    });
                    // The rest of the row (not the trash button) goes to the keyframe.
                    let rest = row.response.rect.with_max_x(row.inner - 2.0);
                    if ui.interact(rest, ui.scope_id().with(("keyframe row", i)), Sense::click()).on_hover_text("Go to this keyframe.").clicked() {
                        go = Some(k.frame);
                    }
                    if here && i + 1 < keyframes.len() {
                        let mut e = k.ease;
                        style::row(ui, "To next", "How the view moves on to the next keyframe.", |ui| {
                            if style::segmented(ui, &mut e, &EASES) {
                                ease = Some((i, e));
                            }
                        });
                    }
                });
        }
        ui.horizontal(|ui| {
            let add = ui
                .add_enabled(
                    !equirect && current.is_none(),
                    egui::Button::new("Add keyframe   K").min_size(egui::vec2(ui.available_width() * 0.6, 30.0)),
                )
                .on_hover_text("Pin the current view to the playhead's moment. (K)")
                .on_disabled_hover_text(if equirect {
                    "Keyframes frame the exported video: switch to the Normal or Planet view to set them."
                } else {
                    "There's a keyframe here already: changes to the view are saved in it."
                });
            if add.clicked() {
                self.add_keyframe();
            }
            if !keyframes.is_empty()
                && ui
                    .add(egui::Button::new("Remove all").min_size(egui::vec2(ui.available_width(), 30.0)))
                    .on_hover_text(keys("Remove every keyframe; the view stays as it is now. (⌘Z brings them back)"))
                    .clicked()
            {
                self.end_key_edit();
                self.edit.change(|p| p.keyframes.clear());
            }
        });
        if self.loose.is_some() {
            ui.label(
                egui::RichText::new(
                    "The view here was changed by hand. Add a keyframe to keep it; moving the playhead goes back to the keyframed view.",
                )
                .color(style::WARN),
            );
        } else if equirect && !keyframes.is_empty() {
            ui.label(
                egui::RichText::new("The 360° view shows the whole sphere; switch to Normal or Planet to see and change the keyframed framing.")
                    .color(style::TEXT_WEAK),
            );
        }
        if let Some((i, e)) = ease {
            self.end_key_edit();
            self.edit.change(|p| p.keyframes.set_ease(i, e));
        }
        if let Some(i) = remove {
            self.remove_keyframe(i);
        }
        if let Some(frame) = go {
            self.go_to_frame(frame);
        }
    }

    /// A note at the top of the view saying what changing it does now.
    pub(crate) fn keyframe_badge(&self, ui: &egui::Ui, rect: egui::Rect) {
        if self.playing || self.view.projection == Projection::Equirect {
            return;
        }
        let n = self.edit.project.keyframes.len();
        let (text, fill) = match (self.current_keyframe(), self.loose.is_some()) {
            (Some(i), _) => (format!("◆  Keyframe {} of {n}  ·  changes to the view are saved in it", i + 1), style::ACCENT.gamma_multiply(0.9)),
            (None, true) => ("Changed by hand  ·  press K to keep it as a keyframe".to_string(), Color32::from_rgb(120, 80, 20)),
            (None, false) if n > 0 => ("Keyframed view  ·  press K to add a keyframe here".to_string(), Color32::from_black_alpha(150)),
            _ => return,
        };
        let galley = ui.painter().layout_no_wrap(text, egui::FontId::proportional(12.5), Color32::WHITE);
        let pad = egui::vec2(10.0, 5.0);
        let size = galley.size() + pad * 2.0;
        let badge = egui::Rect::from_min_size(egui::pos2(rect.center().x - size.x / 2.0, rect.top() + 10.0), size);
        ui.painter().rect_filled(badge, 12.0, fill);
        ui.painter().galley(badge.min + pad, galley, Color32::WHITE);
    }
}
