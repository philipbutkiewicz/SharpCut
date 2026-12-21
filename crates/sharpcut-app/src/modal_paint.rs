//! Keeps video moving while a Windows menu is open or the window is being dragged.
//!
//! winit's hidden helper window asks for a new paint after every message it gets. Frames arrive
//! as messages, so inside those modal loops the helper always has a paint pending and Windows
//! never reaches ours. Ours is then painted directly, once per frame.
//!
//! With the drag held still, Windows can stop showing our frames for a few seconds. A paint then
//! blocks for a second, and the paints queued behind it delay the mouse release. So after a slow
//! paint in such a loop every paint is swallowed for a short hold, then one is asked for again.
//! Leaving the loop ends the hold at once, with one paint to see whether frames are taken again;
//! if that one is slow too, the hold starts over.

#[cfg(windows)]
pub use imp::frame_shown;

#[cfg(not(windows))]
pub fn frame_shown(_window: &slint::Window) {}

#[cfg(windows)]
mod imp {
    use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
    use std::sync::{Mutex, MutexGuard};
    use std::time::{Duration, Instant};

    use slint::winit_030::WinitWindowAccessor;
    use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        RDW_INTERNALPAINT, RDW_INVALIDATE, RDW_UPDATENOW, RedrawWindow, ValidateRect,
    };
    use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
    use windows::Win32::UI::WindowsAndMessaging::{
        KillTimer, PostMessageW, SetTimer, WM_APP, WM_ENTERMENULOOP, WM_ENTERSIZEMOVE,
        WM_EXITMENULOOP, WM_EXITSIZEMOVE, WM_PAINT, WM_TIMER,
    };

    const PAINT_NOW: u32 = WM_APP + 0x53;
    static HOOKED: AtomicIsize = AtomicIsize::new(0);
    static MODAL: AtomicBool = AtomicBool::new(false);
    static HELD_UNTIL: Mutex<Option<Instant>> = Mutex::new(None);
    /// A loop ended during a hold and no paint since has been quick.
    static PROBING: AtomicBool = AtomicBool::new(false);
    const SLOW_PAINT: Duration = Duration::from_millis(500);
    const HOLD: Duration = Duration::from_secs(4);
    /// A release right after the first slow paint was followed by 3.8 s of refused frames.
    const PROBE_HOLD: Duration = Duration::from_secs(3);
    const HOLD_TIMER: usize = PAINT_NOW as usize;

    /// Call on the UI thread after a new picture is set.
    pub fn frame_shown(window: &slint::Window) {
        let hwnd = match HOOKED.load(Ordering::Relaxed) {
            0 => match hook(window) {
                Some(h) => h,
                None => return,
            },
            h => HWND(h as *mut _),
        };
        // Painting from here would be inside winit's handler, which only queues the paint.
        if MODAL.load(Ordering::Relaxed) {
            let _ = unsafe { PostMessageW(Some(hwnd), PAINT_NOW, WPARAM(0), LPARAM(0)) };
        }
    }

    fn hook(window: &slint::Window) -> Option<HWND> {
        let hwnd = window.with_winit_window(|w| match w.window_handle().ok()?.as_raw() {
            RawWindowHandle::Win32(h) => Some(HWND(h.hwnd.get() as *mut _)),
            _ => None,
        })??;
        if !unsafe { SetWindowSubclass(hwnd, Some(procedure), PAINT_NOW as usize, 0) }.as_bool() {
            return None;
        }
        HOOKED.store(hwnd.0 as isize, Ordering::Relaxed);
        Some(hwnd)
    }

    fn held_until() -> MutexGuard<'static, Option<Instant>> {
        HELD_UNTIL.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Without the timer nothing would ask for the paint again, so then there is no hold.
    fn hold(hwnd: HWND, time: Duration) {
        if unsafe { SetTimer(Some(hwnd), HOLD_TIMER, time.as_millis() as u32, None) } != 0 {
            *held_until() = Some(Instant::now() + time);
        }
    }

    /// Slint waits for a swallowed paint and asks for no other.
    fn repaint(hwnd: HWND) {
        let flags = RDW_INVALIDATE | RDW_INTERNALPAINT;
        let _ = unsafe { RedrawWindow(Some(hwnd), None, None, flags) };
    }

    unsafe extern "system" fn procedure(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _id: usize,
        _data: usize,
    ) -> LRESULT {
        match message {
            WM_ENTERMENULOOP | WM_ENTERSIZEMOVE => MODAL.store(true, Ordering::Relaxed),
            WM_EXITMENULOOP | WM_EXITSIZEMOVE => {
                MODAL.store(false, Ordering::Relaxed);
                if held_until().take().is_some() {
                    let _ = unsafe { KillTimer(Some(hwnd), HOLD_TIMER) };
                    PROBING.store(true, Ordering::Relaxed);
                    repaint(hwnd);
                }
            }
            PAINT_NOW => {
                let _ =
                    unsafe { RedrawWindow(Some(hwnd), None, None, RDW_INVALIDATE | RDW_UPDATENOW) };
                return LRESULT(0);
            }
            WM_PAINT => {
                if held_until().is_some_and(|until| Instant::now() < until) {
                    let _ = unsafe { ValidateRect(Some(hwnd), None) };
                    return LRESULT(0);
                }
                let modal = MODAL.load(Ordering::Relaxed);
                let probing = PROBING.load(Ordering::Relaxed);
                let start = Instant::now();
                let result = unsafe { DefSubclassProc(hwnd, message, wparam, lparam) };
                if start.elapsed() < SLOW_PAINT {
                    PROBING.store(false, Ordering::Relaxed);
                } else if modal || probing {
                    hold(hwnd, if probing { PROBE_HOLD } else { HOLD });
                }
                return result;
            }
            WM_TIMER if wparam.0 == HOLD_TIMER => {
                let _ = unsafe { KillTimer(Some(hwnd), HOLD_TIMER) };
                *held_until() = None;
                repaint(hwnd);
                return LRESULT(0);
            }
            _ => {}
        }
        unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
    }
}
