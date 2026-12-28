//! Windows' half of the maximize button. The window is frameless, so Windows only offers its snap layouts on hovering
//! when the window says that point is a maximize button (HTMAXBUTTON). From then on the mouse over it no longer reaches
//! egui: hover, press and click are read here and the titlebar paints them.
use eframe::egui;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, Ordering::Relaxed};
use std::sync::OnceLock;

#[repr(C)]
#[derive(Default)]
struct Point {
    x: i32,
    y: i32,
}

#[repr(C)]
struct TrackMouseEventArgs {
    size: u32,
    flags: u32,
    hwnd: isize,
    hover_time: u32,
}

#[link(name = "user32")]
extern "system" {
    fn SetWindowLongPtrW(hwnd: isize, index: i32, value: isize) -> isize;
    fn CallWindowProcW(prev: isize, hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize;
    fn ScreenToClient(hwnd: isize, point: *mut Point) -> i32;
    fn TrackMouseEvent(args: *mut TrackMouseEventArgs) -> i32;
    fn IsZoomed(hwnd: isize) -> i32;
    fn PostMessageW(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> i32;
}

const GWLP_WNDPROC: i32 = -4;
const WM_NCHITTEST: u32 = 0x84;
const WM_MOUSEMOVE: u32 = 0x200;
const WM_NCMOUSEMOVE: u32 = 0xA0;
const WM_NCLBUTTONDOWN: u32 = 0xA1;
const WM_NCLBUTTONUP: u32 = 0xA2;
const WM_NCLBUTTONDBLCLK: u32 = 0xA3;
const WM_NCMOUSELEAVE: u32 = 0x2A2;
const WM_SYSCOMMAND: u32 = 0x112;
const HTMAXBUTTON: usize = 9;
const SC_MAXIMIZE: usize = 0xF030;
const SC_RESTORE: usize = 0xF120;
/// TME_LEAVE | TME_NONCLIENT
const LEAVE_NONCLIENT: u32 = 0x2 | 0x10;

static PREV: AtomicIsize = AtomicIsize::new(0);
/// The maximize button in the window's physical pixels: left, top, right, bottom. Empty until it is drawn.
static RECT: [AtomicI32; 4] = [AtomicI32::new(0), AtomicI32::new(0), AtomicI32::new(0), AtomicI32::new(0)];
static HOVERED: AtomicBool = AtomicBool::new(false);
static PRESSED: AtomicBool = AtomicBool::new(false);
static CTX: OnceLock<egui::Context> = OnceLock::new();

/// Put the handler in front of the window's own. Once per process, on the thread that owns the window.
pub fn install(hwnd: isize, ctx: &egui::Context) {
    if CTX.set(ctx.clone()).is_err() {
        return;
    }
    // SAFETY: `proc` has the signature of a window procedure and lives as long as the process; what it replaces is
    // kept and called for every message it does not take. No message arrives in between: this is the window's thread.
    unsafe {
        PREV.store(SetWindowLongPtrW(hwnd, GWLP_WNDPROC, proc as *const () as isize), Relaxed);
    }
}

/// Where the titlebar drew the maximize button.
pub fn set_rect(rect: egui::Rect, pixels_per_point: f32) {
    for (a, v) in RECT.iter().zip([rect.left(), rect.top(), rect.right(), rect.bottom()]) {
        a.store((v * pixels_per_point).round() as i32, Relaxed);
    }
}

/// (hovered, pressed) of the maximize button, as Windows reports them.
pub fn state() -> (bool, bool) {
    (HOVERED.load(Relaxed), PRESSED.load(Relaxed))
}

fn set_state(hovered: bool, pressed: bool) {
    let changed = (HOVERED.swap(hovered, Relaxed) != hovered) | (PRESSED.swap(pressed, Relaxed) != pressed);
    if let Some(ctx) = CTX.get().filter(|_| changed) {
        ctx.request_repaint();
    }
}

fn contains([left, top, right, bottom]: [i32; 4], x: i32, y: i32) -> bool {
    x >= left && x < right && y >= top && y < bottom
}

unsafe extern "system" fn proc(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize {
    match msg {
        WM_NCHITTEST => {
            // screen coordinates, signed: a monitor left of or above the main one has negative ones
            let mut at = Point { x: (lparam & 0xFFFF) as i16 as i32, y: ((lparam >> 16) & 0xFFFF) as i16 as i32 };
            if ScreenToClient(hwnd, &mut at) != 0 && contains(std::array::from_fn(|i| RECT[i].load(Relaxed)), at.x, at.y) {
                return HTMAXBUTTON as isize;
            }
        }
        WM_NCMOUSEMOVE if wparam == HTMAXBUTTON => {
            let mut leave = TrackMouseEventArgs { size: std::mem::size_of::<TrackMouseEventArgs>() as u32, flags: LEAVE_NONCLIENT, hwnd, hover_time: 0 };
            TrackMouseEvent(&mut leave);
            set_state(true, PRESSED.load(Relaxed));
            return 0;
        }
        // a move anywhere else clears it, also after a tap, which never moved over the button
        WM_MOUSEMOVE | WM_NCMOUSEMOVE | WM_NCMOUSELEAVE => set_state(false, false),
        // not passed on: Windows would paint its old buttons over ours
        WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if wparam == HTMAXBUTTON => {
            set_state(true, true);
            return 0;
        }
        WM_NCLBUTTONUP if wparam == HTMAXBUTTON => {
            if PRESSED.load(Relaxed) {
                set_state(true, false);
                PostMessageW(hwnd, WM_SYSCOMMAND, if IsZoomed(hwnd) != 0 { SC_RESTORE } else { SC_MAXIMIZE }, 0);
            }
            return 0;
        }
        _ => {}
    }
    CallWindowProcW(PREV.load(Relaxed), hwnd, msg, wparam, lparam)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_button_holds_its_left_and_top_edge_and_not_its_right_and_bottom_one() {
        let r = [100, 4, 146, 36];
        assert!(contains(r, 100, 4) && contains(r, 145, 35));
        assert!(!contains(r, 146, 10) && !contains(r, 120, 36) && !contains(r, 120, 3));
        assert!(!contains([0; 4], 0, 0), "nothing before the button is drawn");
    }
}
