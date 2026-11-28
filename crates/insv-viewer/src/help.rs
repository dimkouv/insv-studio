//! The keyboard shortcuts and About dialogs.

use eframe::egui;

use crate::{VERSION, keys, style};

#[derive(Default)]
pub struct Help {
    pub shortcuts: bool,
    pub about: bool,
}

const SHORTCUTS: &[(&str, &[(&str, &str)])] = &[
    (
        "Playback",
        &[("Space", "Play / pause"), ("⇧Space", "Play / pause the sequence"), ("Home", "Back to the start"), ("← / →", "Previous / next frame")],
    ),
    (
        "Editing",
        &[
            ("I", "Mark the start of a segment"),
            ("O", "Mark the end of a segment"),
            ("Delete", "Remove the segment at the playhead"),
            ("P", "Save a photo of the frame"),
            ("⌘Z", "Undo"),
            ("⇧⌘Z", "Redo"),
        ],
    ),
    (
        "Keyframes",
        &[
            ("K", "Add a keyframe with the current view"),
            ("⇧K", "Remove the keyframe at the playhead"),
            ("⇧← / ⇧→", "Previous / next keyframe"),
            ("Drag a diamond", "Move a keyframe in time"),
        ],
    ),
    (
        "View",
        &[
            ("Drag", "Look around"),
            ("Scroll", "Zoom"),
            ("1 / 2 / 3", "Normal / 360° / tiny planet"),
            ("H", "Horizon: off / level / lock"),
            ("S", "Stabilization strength"),
            ("R", "Export frame: 9:16 / 16:9"),
            ("Tab", "Show / hide the sidebar"),
        ],
    ),
    (
        "Timeline",
        &[
            ("Drag a cut", "Move it (later cuts stay put)"),
            ("⌥-drag a cut", "Ripple: later cuts move along"),
            ("⌘-drag", "Place freely instead of snapping to the beat"),
        ],
    ),
];

pub fn show(ctx: &egui::Context, help: &mut Help) {
    if ctx.input(|i| i.key_pressed(egui::Key::Questionmark)) && !ctx.egui_wants_keyboard_input() {
        help.shortcuts = !help.shortcuts;
    }
    if help.shortcuts {
        let modal = egui::Modal::new(egui::Id::unique("shortcuts"))
            .frame(egui::Frame::popup(&ctx.style_of(egui::Theme::Dark)).inner_margin(egui::Margin::same(20)))
            .show(ctx, |ui| {
                ui.set_width(460.0);
                ui.heading("Keyboard shortcuts");
                ui.add_space(8.0);
                for (group, items) in SHORTCUTS {
                    ui.add_space(6.0);
                    ui.label(egui::RichText::new(group.to_uppercase()).size(11.0).color(style::TEXT_FAINT).family(style::strong_family()));
                    for (key, what) in *items {
                        ui.horizontal(|ui| {
                            let key = keys(key);
                            egui::Frame::new()
                                .fill(style::RAISED)
                                .corner_radius(egui::CornerRadius::same(4))
                                .inner_margin(egui::Margin::symmetric(8, 2))
                                .show(ui, |ui| {
                                    ui.set_min_width(118.0);
                                    ui.label(egui::RichText::new(key).monospace().color(style::TEXT));
                                });
                            ui.label(egui::RichText::new(*what).color(style::TEXT_WEAK));
                        });
                    }
                }
                ui.add_space(12.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add(style::primary_button("Done")).clicked() {
                        help.shortcuts = false;
                    }
                    if ui.button("About").clicked() {
                        help.shortcuts = false;
                        help.about = true;
                    }
                });
            });
        if modal.should_close() {
            help.shortcuts = false;
        }
    }
    if help.about {
        let modal = egui::Modal::new(egui::Id::unique("about"))
            .frame(egui::Frame::popup(&ctx.style_of(egui::Theme::Dark)).inner_margin(egui::Margin::same(24)))
            .show(ctx, |ui| {
                ui.set_width(400.0);
                ui.vertical_centered(|ui| {
                    crate::app::logo(ui, 64.0);
                    ui.add_space(6.0);
                    ui.heading("INSV Studio");
                    ui.label(egui::RichText::new(format!("Version {VERSION}")).color(style::TEXT_WEAK));
                    ui.add_space(8.0);
                    ui.label("View, cut and export Insta360 .insv 360° video.");
                    ui.add_space(8.0);
                    ui.label(egui::RichText::new("Free software under the GNU General Public License v3 or later.").small().color(style::TEXT_WEAK));
                    ui.label(
                        egui::RichText::new("An independent project, not affiliated with or endorsed by Insta360.").small().color(style::TEXT_FAINT),
                    );
                    ui.add_space(6.0);
                    ui.hyperlink_to("github.com/dimkouv/insv-studio", "https://github.com/dimkouv/insv-studio");
                    ui.add_space(12.0);
                    if ui.add(style::primary_button("Close")).clicked() {
                        help.about = false;
                    }
                });
            });
        if modal.should_close() {
            help.about = false;
        }
    }
}
