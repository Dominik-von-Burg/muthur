//! The window on Linux, under Wayland and X11: its icon, what is said when no window opens, the fonts, and the desktop's settings
//! for the theme and for less motion (those of GNOME, which other desktops keep too; read once, at the start).
use super::Fonts;
use crate::theme::Faces;
use eframe::egui;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

/// Why a file cannot be read that is there.
pub const NOT_READABLE: &str = "You are not allowed to read this file.";
/// The name of the .desktop file, by which the desktop finds the window's icon.
const APP_ID: &str = "muthur";

/// The window has just been made.
pub fn adopt(_: &eframe::CreationContext<'_>) {}

/// The file of a release that holds MUTHUR for this system.
pub fn release_asset(tag: &str) -> String {
    format!("{tag}-linux-{}.tar.gz", std::env::consts::ARCH)
}

/// The program that unpacks it.
pub fn tar() -> String {
    "tar".into()
}

pub fn viewport(v: egui::ViewportBuilder) -> egui::ViewportBuilder {
    // made from assets/icon.ico (scripts/icons.py). Wayland takes the icon from the .desktop file instead
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../../../../assets/icon.png")).unwrap_or_default();
    v.with_icon(icon).with_app_id(APP_ID)
}

/// Only Windows keeps the mouse over its maximize button to itself.
pub fn maximize_button(_: egui::Rect, _: f32) -> (bool, bool) {
    (false, false)
}

/// A setting of the desktop. None: it has none.
fn setting(key: &str) -> Option<String> {
    let o = Command::new("gsettings").args(["get", "org.gnome.desktop.interface", key]).output().ok()?;
    o.status.success().then(|| String::from_utf8_lossy(&o.stdout).trim().trim_matches('\'').to_string())
}

/// The theme the user chose for the desktop: egui does not know it here.
pub fn theme() -> Option<egui::Theme> {
    Some(if setting("color-scheme")? == "prefer-dark" { egui::Theme::Dark } else { egui::Theme::Light })
}

/// The desktop is set to show no animations.
pub fn reduced_motion() -> bool {
    static OFF: OnceLock<bool> = OnceLock::new();
    *OFF.get_or_init(|| setting("enable-animations").as_deref() == Some("false"))
}

/// Every font file below `dir`, by its name.
fn font_files(dir: &Path, depth: usize, out: &mut HashMap<String, PathBuf>) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            if depth > 0 {
                font_files(&p, depth - 1, out);
            }
        } else {
            out.entry(e.file_name().to_string_lossy().into_owned()).or_insert(p);
        }
    }
}

/// IBM Plex Sans when installed, else Noto Sans, else DejaVu Sans, else egui's own.
pub fn fonts() -> Fonts {
    let mut files = HashMap::new();
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        font_files(&home.join(".local/share/fonts"), 5, &mut files);
        font_files(&home.join(".fonts"), 5, &mut files);
    }
    for d in ["/usr/local/share/fonts", "/usr/share/fonts"] {
        font_files(Path::new(d), 5, &mut files);
    }
    let read = |name: &str| ["ttf", "otf"].iter().find_map(|x| std::fs::read(files.get(&format!("{name}.{x}"))?).ok());
    let family = |regular: &str, medium: &str, semibold: &str| read(regular).map(|r| Faces { regular: Some(r), medium: read(medium), semibold: read(semibold) });
    let faces = family("IBMPlexSans-Regular", "IBMPlexSans-Medium", "IBMPlexSans-SemiBold")
        .or_else(|| family("NotoSans-Regular", "NotoSans-Medium", "NotoSans-SemiBold"))
        .or_else(|| family("DejaVuSans", "", "DejaVuSans-Bold"))
        .unwrap_or_default();
    Fonts { faces, symbols: read("NotoSansSymbols2-Regular").or_else(|| read("DejaVuSans")), caption: None }
}

/// Tell the user another window is open. Bringing that one to the front is up to the desktop.
pub fn already_running() {
    say("MUTHUR is already running.");
}

/// A small window with a text, for when the window itself does not open. Also on stderr, should no window open at all.
pub fn say(text: &str) {
    eprintln!("{text}");
    let text = text.to_string();
    let v = viewport(egui::ViewportBuilder::default().with_inner_size([460.0, 180.0]).with_title("MUTHUR"));
    let shown = eframe::run_ui_native(APP_ID, eframe::NativeOptions { viewport: v, ..Default::default() }, move |ui, _| {
        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().max_height(110.0).show(ui, |ui| ui.label(&text));
            ui.add_space(12.0);
            if ui.button("OK").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape) || i.key_pressed(egui::Key::Enter)) {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
            }
        });
    });
    if let Err(e) = shown {
        eprintln!("No window could be opened: {e}");
    }
}

/// The frameless main window needs an alpha channel for its rounded corners.
pub fn main_viewport(v: egui::ViewportBuilder) -> egui::ViewportBuilder {
    viewport(v.with_transparent(true))
}

/// Clear only the pixels outside the corner arcs, after the UI has painted.
pub fn round_corners(ctx: &egui::Context) {
    if ctx.input(|i| i.viewport().maximized == Some(true) || i.viewport().fullscreen == Some(true)) {
        return;
    }
    let rect = ctx.viewport_rect();
    let callback = eframe::egui_glow::CallbackFn::new(|info, painter| {
        use eframe::glow::{self, HasContext};
        let [w, h] = info.screen_size_px.map(|n| n as i32);
        let r = (8.0 * info.pixels_per_point).round() as i32;
        let r = r.min(w / 2).min(h / 2);
        let gl = painter.gl();
        // SAFETY: the renderer's context is current during this callback.
        // The renderer restores its drawing state afterwards.
        unsafe {
            gl.enable(glow::SCISSOR_TEST);
            gl.clear_color(0.0, 0.0, 0.0, 0.0);
            for y in 0..r {
                let dy = r as f32 - y as f32 - 0.5;
                let cut = (r as f32 - ((r * r) as f32 - dy * dy).sqrt()).round() as i32;
                if cut > 0 {
                    for x in [0, w - cut] {
                        for row in [y, h - 1 - y] {
                            gl.scissor(x, row, cut, 1);
                            gl.clear(glow::COLOR_BUFFER_BIT);
                        }
                    }
                }
            }
        }
    });
    ctx.layer_painter(egui::LayerId::new(egui::Order::Debug, egui::Id::new("window-corners")))
        .add(egui::PaintCallback { rect, callback: std::sync::Arc::new(callback) });
}
