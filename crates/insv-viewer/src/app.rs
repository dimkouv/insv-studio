//! The application shell: the welcome screen, opening a recording (decoded
//! and calibrated in the background), the editor, and the screen shown when
//! a file can't be opened. Opening another file switches in place.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

use eframe::{
    egui::{self, Color32},
    egui_wgpu::RenderState,
};
use insv::Insv;
use insv_render::Scene;

use crate::{
    Viewer,
    help::{self, Help},
    icons::{self, Icon},
    open, style,
};

/// What the editor asks the shell to do.
pub enum Request {
    Open(PathBuf),
}

type Loaded = anyhow::Result<(Arc<Insv>, Scene)>;

enum Screen {
    Welcome,
    Loading { path: PathBuf, result: mpsc::Receiver<Loaded>, started: Instant },
    Editor(Box<Viewer>),
    Failed(open::ErrorScreen),
}

pub struct App {
    screen: Screen,
    render_state: RenderState,
    recent: Vec<PathBuf>,
    help: Help,
    logo: Option<egui::TextureHandle>,
    /// `INSV_UI_SCREENSHOT` on screens other than the editor (which handles it itself).
    screenshot: Option<(PathBuf, Instant, Duration, bool)>,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, path: Option<PathBuf>) -> anyhow::Result<Self> {
        style::apply(&cc.egui_ctx);
        let render_state = cc.wgpu_render_state.clone().ok_or_else(|| anyhow::anyhow!("no GPU renderer available (Vulkan is required)"))?;
        let screenshot = std::env::var_os("INSV_UI_SCREENSHOT").map(|p| {
            let after = std::env::var("INSV_UI_AFTER_MS").ok().and_then(|s| s.parse().ok()).unwrap_or(1500);
            (PathBuf::from(p), Instant::now(), Duration::from_millis(after), false)
        });
        let mut app = Self { screen: Screen::Welcome, render_state, recent: open::recent(), help: Help::default(), logo: None, screenshot };
        if let Some(path) = path {
            app.open(&cc.egui_ctx, path);
        }
        Ok(app)
    }

    /// Starts opening `path`: reading and lens calibration run in the background.
    fn open(&mut self, ctx: &egui::Context, path: PathBuf) {
        let (tx, rx) = mpsc::channel();
        let p = path.clone();
        let repaint = ctx.clone();
        std::thread::Builder::new()
            .name("insv-open".into())
            .spawn(move || {
                let result = (|| -> Loaded {
                    let file = Arc::new(Insv::open(&p)?);
                    let scene = Scene::calibrated(&file)?;
                    Ok((file, scene))
                })();
                let _ = tx.send(result);
                repaint.request_repaint();
            })
            .expect("spawning the open thread");
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(crate::window_title(Some(&path))));
        self.screen = Screen::Loading { path, result: rx, started: Instant::now() };
    }

    fn home(&mut self, ctx: &egui::Context) {
        self.recent = open::recent();
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(crate::window_title(None)));
        self.screen = Screen::Welcome;
    }

    fn take_screenshot(&mut self, ctx: &egui::Context) {
        if matches!(self.screen, Screen::Editor(_) | Screen::Loading { .. }) {
            return;
        }
        let Some((path, started, after, requested)) = &mut self.screenshot else { return };
        ctx.request_repaint();
        if !*requested && started.elapsed() >= *after {
            *requested = true;
            let path = path.clone();
            ctx.request_screenshot(move |image| {
                let [w, h] = image.size;
                let rgba: Vec<u8> = image.pixels.iter().flat_map(|c| c.to_array()).collect();
                let _ = image::save_buffer(&path, &rgba, w as u32, h as u32, image::ExtendedColorType::Rgba8);
                std::process::exit(0);
            });
        }
    }

    fn logo(&mut self, ctx: &egui::Context) -> egui::TextureHandle {
        self.logo
            .get_or_insert_with(|| {
                let png = image::load_from_memory(include_bytes!("../../../assets/logo.png")).map(|i| i.to_rgba8());
                let image = match png {
                    Ok(i) => egui::ColorImage::from_rgba_unmultiplied([i.width() as usize, i.height() as usize], i.as_raw()),
                    Err(_) => egui::ColorImage::filled([1, 1], Color32::TRANSPARENT),
                };
                ctx.load_texture("logo", image, egui::TextureOptions::LINEAR)
            })
            .clone()
    }
}

/// The app icon, `size` points square (for the About dialog).
pub fn logo(ui: &mut egui::Ui, size: f32) {
    let texture = ui.ctx().data_mut(|d| d.get_temp::<egui::TextureHandle>(egui::Id::unique("app logo")));
    if let Some(t) = texture {
        ui.add(egui::Image::new(&t).fit_to_exact_size(egui::vec2(size, size)));
    }
}

/// A recording dropped on the window, if any.
fn dropped_recording(ctx: &egui::Context) -> Option<PathBuf> {
    ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).find(|p| open::is_recording(p)))
}

/// A dimmed overlay while files are dragged over the window.
fn drop_overlay(ctx: &egui::Context) {
    if !ctx.input(|i| !i.raw.hovered_files.is_empty()) {
        return;
    }
    let screen = ctx.content_rect();
    let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("drop overlay")));
    painter.rect_filled(screen, 0.0, Color32::from_black_alpha(170));
    let inner = screen.shrink(24.0);
    painter.rect_stroke(inner, 16.0, egui::Stroke::new(2.0, style::ACCENT), egui::StrokeKind::Inside);
    painter.text(inner.center(), egui::Align2::CENTER_CENTER, "Drop to open", egui::FontId::new(24.0, style::strong_family()), Color32::WHITE);
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let logo = self.logo(&ctx);
        ctx.data_mut(|d| d.insert_temp(egui::Id::unique("app logo"), logo.clone()));

        let mut open_path = None;
        match &mut self.screen {
            Screen::Welcome => {
                if let Some(path) = welcome(ui, &self.recent, &logo, &mut self.help) {
                    open_path = Some(path);
                }
            }
            Screen::Loading { path, result, started } => {
                loading(ui, path, *started);
                match result.try_recv() {
                    Ok(Ok((file, scene))) => match Viewer::new(&self.render_state, file, scene) {
                        Ok(viewer) => {
                            open::remember(path);
                            self.screen = Screen::Editor(Box::new(viewer));
                        }
                        Err(e) => self.screen = Screen::Failed(open::ErrorScreen::new(path, &e)),
                    },
                    Ok(Err(e)) => self.screen = Screen::Failed(open::ErrorScreen::new(path, &e)),
                    Err(mpsc::TryRecvError::Empty) => ctx.request_repaint_after(Duration::from_millis(50)),
                    Err(mpsc::TryRecvError::Disconnected) => {
                        self.screen = Screen::Failed(open::ErrorScreen::new(path, &anyhow::anyhow!("opening the file stopped unexpectedly")))
                    }
                }
            }
            Screen::Editor(viewer) => {
                eframe::App::ui(viewer.as_mut(), ui, frame);
                match viewer.request.take() {
                    Some(Request::Open(path)) => open_path = Some(path),
                    None => {}
                }
            }
            Screen::Failed(error) => match error.show(ui) {
                Some(open::Action::Open(path)) => open_path = Some(path),
                Some(open::Action::Home) => self.home(&ctx),
                None => {}
            },
        }
        if !matches!(self.screen, Screen::Editor(_)) {
            help::show(&ctx, &mut self.help);
            if let Some(path) = dropped_recording(&ctx) {
                open_path = Some(path);
            }
        }
        if let Some(path) = open_path {
            // Drop the current editor (stopping its decoders and sound) first.
            self.screen = Screen::Welcome;
            self.open(&ctx, path);
        }
        drop_overlay(&ctx);
        self.take_screenshot(&ctx);
    }
}

/// The start screen. Returns a recording to open.
fn welcome(ui: &mut egui::Ui, recent: &[PathBuf], logo: &egui::TextureHandle, help: &mut Help) -> Option<PathBuf> {
    let mut open = None;
    egui::CentralPanel::default().frame(egui::Frame::new().fill(style::BG)).show(ui, |ui| {
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            let top = ((ui.available_height() - 520.0) * 0.4).max(32.0);
            ui.add_space(top);
            ui.vertical_centered(|ui| {
                ui.set_max_width(520.0);
                ui.add(egui::Image::new(logo).fit_to_exact_size(egui::vec2(84.0, 84.0)));
                ui.add_space(10.0);
                ui.label(style::strong("INSV Studio").size(30.0).color(style::TEXT));
                ui.label(egui::RichText::new("View, cut and export Insta360 360° video").size(15.0).color(style::TEXT_WEAK));
                ui.add_space(26.0);
                let button = egui::Button::new(style::strong("Open a video…").size(15.0).color(Color32::WHITE))
                    .fill(style::ACCENT)
                    .min_size(egui::vec2(240.0, 44.0))
                    .corner_radius(egui::CornerRadius::same(8));
                if ui.add(button).on_hover_text("Choose an .insv recording from your camera or computer").clicked() {
                    open = crate::open::pick_recording();
                }
                ui.add_space(8.0);
                ui.label(egui::RichText::new("or drop an .insv file anywhere in this window").color(style::TEXT_FAINT));

                if !recent.is_empty() {
                    ui.add_space(34.0);
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("RECENT")
                                .size(11.0)
                                .color(style::TEXT_FAINT)
                                .family(style::strong_family())
                                .extra_letter_spacing(0.8),
                        );
                    });
                    ui.add_space(2.0);
                    for path in recent.iter().take(6) {
                        if recent_row(ui, path) {
                            open = Some(path.clone());
                        }
                    }
                }
                ui.add_space(30.0);
                ui.horizontal(|ui| {
                    let width = 196.0;
                    ui.add_space(((ui.available_width() - width) / 2.0).max(0.0));
                    if icons::button(ui, Icon::Keyboard, 16.0).on_hover_text("Keyboard shortcuts (?)").clicked() {
                        help.shortcuts = true;
                    }
                    if icons::button(ui, Icon::Info, 16.0).on_hover_text("About INSV Studio").clicked() {
                        help.about = true;
                    }
                    ui.label(egui::RichText::new(format!("Version {}", crate::VERSION)).color(style::TEXT_FAINT));
                });
            });
        });
    });
    open
}

/// One recent file; `true` when clicked.
fn recent_row(ui: &mut egui::Ui, path: &Path) -> bool {
    let exists = path.exists();
    let name = path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let folder = path.parent().map_or_else(String::new, |p| {
        let home = std::env::var("HOME").unwrap_or_default();
        let s = p.display().to_string();
        if !home.is_empty() && s.starts_with(&home) { format!("~{}", &s[home.len()..]) } else { s }
    });
    let detail = if exists {
        let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0) as f64;
        format!("{folder}  ·  {:.1} GB", size / 1e9)
    } else {
        format!("{folder}  ·  not available (card removed?)")
    };
    let (rect, response) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 48.0), egui::Sense::click());
    let response = response.on_hover_text(path.display().to_string());
    let fill = if response.hovered() && exists { style::HOVER } else { style::PANEL };
    ui.painter().rect_filled(rect, 8.0, fill);
    let icon = egui::Rect::from_center_size(rect.left_center() + egui::vec2(24.0, 0.0), egui::vec2(18.0, 18.0));
    icons::paint(ui.painter(), icon, Icon::Film, if exists { style::ACCENT } else { style::TEXT_FAINT });
    let x = rect.left() + 48.0;
    ui.painter().text(
        egui::pos2(x, rect.top() + 15.0),
        egui::Align2::LEFT_CENTER,
        &name,
        egui::FontId::new(13.5, style::strong_family()),
        if exists { style::TEXT } else { style::TEXT_FAINT },
    );
    let mut job = egui::text::LayoutJob::single_section(detail, egui::TextFormat::simple(egui::FontId::proportional(12.0), style::TEXT_FAINT));
    job.wrap = egui::text::TextWrapping { max_width: rect.right() - x - 12.0, max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
    let detail_galley = ui.painter().layout_job(job);
    ui.painter().galley(egui::pos2(x, rect.top() + 25.0), detail_galley, style::TEXT_FAINT);
    ui.add_space(2.0);
    exists && response.clicked()
}

/// While a recording opens.
fn loading(ui: &mut egui::Ui, path: &Path, started: Instant) {
    egui::CentralPanel::default().frame(egui::Frame::new().fill(style::BG)).show(ui, |ui| {
        ui.add_space((ui.available_height() * 0.4 - 40.0).max(20.0));
        ui.vertical_centered(|ui| {
            ui.add(egui::Spinner::new().size(36.0).color(style::ACCENT));
            ui.add_space(14.0);
            let name = path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
            ui.label(style::strong(format!("Opening {name}")).size(16.0));
            let stage = if started.elapsed() < Duration::from_millis(400) {
                "Reading the recording…"
            } else {
                "Calibrating the lenses from the footage…"
            };
            ui.label(egui::RichText::new(stage).color(style::TEXT_WEAK));
        });
    });
}
