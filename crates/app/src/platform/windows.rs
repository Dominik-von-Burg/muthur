//! The window on Windows: its icon and maximize button, what is said when no window opens, the fonts, and the setting for less
//! motion. egui follows the light or dark theme itself.
mod caption;

use super::Fonts;
use crate::theme::Faces;
use eframe::egui;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::path::PathBuf;

/// Why a file cannot be read that is there.
pub const NOT_READABLE: &str = "Windows does not allow reading this file. Another program may have locked it.";

/// The file of a release that holds MUTHUR for this system.
pub fn release_asset(tag: &str) -> String {
    format!("{tag}.zip")
}

/// The program that unpacks it: Windows' own tar, which reads zip files (the tar of Git does not).
pub fn tar() -> String {
    format!("{}\\System32\\tar.exe", std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into()))
}

/// The window has just been made.
pub fn adopt(cc: &eframe::CreationContext<'_>) {
    if let Ok(RawWindowHandle::Win32(window)) = cc.window_handle().map(|h| h.as_raw()) {
        keep_window_icon(window.hwnd.get());
        caption::install(window.hwnd.get(), &cc.egui_ctx);
    }
}

/// An empty icon keeps eframe from setting its own "e"; `keep_window_icon` sets ours.
pub fn viewport(v: egui::ViewportBuilder) -> egui::ViewportBuilder {
    v.with_icon(egui::IconData::default())
}

/// The maximize button was drawn at `rect`. Whether the mouse is over it and holds it down, when only the system knows.
pub fn maximize_button(rect: egui::Rect, pixels_per_point: f32) -> (bool, bool) {
    caption::set_rect(rect, pixels_per_point);
    caption::state()
}

/// The theme the user chose for the system, unless egui knows it.
pub fn theme() -> Option<egui::Theme> {
    None
}

/// The "Animation effects" setting (SPI_GETCLIENTAREAANIMATION) is off.
pub fn reduced_motion() -> bool {
    const SPI_GETCLIENTAREAANIMATION: u32 = 0x1042;
    let mut on: i32 = 1;
    // SAFETY: the documented call with a pointer to a BOOL that outlives it.
    let ok = unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&mut on as *mut i32).cast(), 0) };
    ok != 0 && on == 0
}

/// IBM Plex Sans when installed, else Segoe UI.
pub fn fonts() -> Fonts {
    let dirs: Vec<PathBuf> = [Some(PathBuf::from("C:\\Windows\\Fonts")), std::env::var_os("LOCALAPPDATA").map(|l| PathBuf::from(l).join("Microsoft\\Windows\\Fonts"))].into_iter().flatten().collect();
    let read = |f: &str| dirs.iter().find_map(|d| std::fs::read(d.join(f)).ok());
    let plex = read("IBMPlexSans-Regular.ttf");
    let faces = if plex.is_some() {
        Faces { regular: plex, medium: read("IBMPlexSans-Medium.ttf"), semibold: read("IBMPlexSans-SemiBold.ttf") }
    } else {
        Faces { regular: read("segoeui.ttf"), medium: None, semibold: read("seguisb.ttf") }
    };
    // Windows 11's icon font, else Windows 10's
    Fonts { faces, symbols: read("seguisym.ttf"), caption: read("SegoeIcons.ttf").or_else(|| read("segmdl2.ttf")) }
}

#[link(name = "user32")]
extern "system" {
    fn MessageBoxW(hwnd: isize, text: *const u16, caption: *const u16, kind: u32) -> i32;
    fn FindWindowW(class: *const u16, title: *const u16) -> isize;
    fn ShowWindow(hwnd: isize, cmd: i32) -> i32;
    fn SetForegroundWindow(hwnd: isize) -> i32;
    fn SystemParametersInfoW(action: u32, param: u32, pv: *mut core::ffi::c_void, win_ini: u32) -> i32;
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Tell the user another window is open, and bring that one to the front when it can be found.
pub fn already_running() {
    let title = wide("MUTHUR");
    // SAFETY: plain Win32 calls with NUL-terminated UTF-16 strings that outlive the calls.
    unsafe {
        let h = FindWindowW(std::ptr::null(), title.as_ptr());
        if h != 0 {
            ShowWindow(h, 9); // SW_RESTORE
            SetForegroundWindow(h);
        }
    }
    say("MUTHUR is already running.");
}

/// A message box, for when there is no window to say it in.
pub fn say(text: &str) {
    // SAFETY: NUL-terminated UTF-16 strings that outlive the call; 0x40 is MB_ICONINFORMATION.
    unsafe {
        MessageBoxW(0, wide(text).as_ptr(), wide("MUTHUR").as_ptr(), 0x40);
    }
}

// Resource id of the icon in app.rc.
const ICON: usize = 1;

#[link(name = "user32")]
extern "system" {
    fn SendMessageW(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize;
    fn GetSystemMetrics(index: i32) -> i32;
    fn LoadImageW(instance: isize, name: usize, kind: u32, cx: i32, cy: i32, flags: u32) -> isize;
}

#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleW(name: *const u16) -> isize;
}

/// Keep the .exe's icon on the window, for the taskbar and Alt-Tab, each at its own size. A thread of its own,
/// because a minimized window paints no frames. It compares with the window's current icon, so it also replaces the
/// one eframe sets on its first focused frame.
fn keep_window_icon(hwnd: isize) {
    std::thread::spawn(move || loop {
        // (ICON_SMALL, SM_CXSMICON) and (ICON_BIG, SM_CXICON)
        for (which, metric) in [(0, 49), (1, 11)] {
            // SAFETY: plain Win32 calls; LR_SHARED icons are cached by Windows and must not be destroyed. A window
            // that is gone makes SendMessageW return 0.
            unsafe {
                let px = GetSystemMetrics(metric);
                let icon = LoadImageW(GetModuleHandleW(std::ptr::null()), ICON, 1 /* IMAGE_ICON */, px, px, 0x8000 /* LR_SHARED */);
                if icon != 0 && SendMessageW(hwnd, 0x7F /* WM_GETICON */, which, 0) != icon {
                    SendMessageW(hwnd, 0x80 /* WM_SETICON */, which, icon);
                }
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    });
}

/// Native window corners are managed by the system.
pub fn main_viewport(v: egui::ViewportBuilder) -> egui::ViewportBuilder {
    viewport(v)
}

pub fn round_corners(_: &egui::Context) {}
