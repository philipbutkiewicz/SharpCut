//! Reads the OS light/dark scheme and forces the native chrome to match the setting.
//! Inert until `start`, so headless tests never touch the platform.

use std::cell::{Cell, RefCell};
use std::time::Duration;

use slint::ComponentHandle;

use crate::{MainWindow, Theme};

const POLL: Duration = Duration::from_secs(1);

thread_local! {
    static STARTED: Cell<bool> = const { Cell::new(false) };
    static TIMER: RefCell<slint::Timer> = RefCell::new(slint::Timer::default());
}

/// Call on the UI thread. A poll, because a forced window gets no OS change events.
pub fn start(win: &MainWindow, appearance: i32) {
    STARTED.set(true);
    win.global::<Theme>().set_appearance(appearance);
    sync(win);
    let weak = win.as_weak();
    TIMER.with_borrow(|t| {
        t.start(slint::TimerMode::Repeated, POLL, move || {
            if let Some(win) = weak.upgrade() {
                sync(&win);
            }
        });
    });
}

pub fn sync(win: &MainWindow) {
    if !STARTED.get() {
        return;
    }
    let theme = win.global::<Theme>();
    if let Some(dark) = os_dark() {
        theme.set_os(if dark { 2 } else { 1 });
    }
    force_chrome(win, theme.get_appearance());
}

/// The application appearance covers title bar, menus and file dialogs.
#[cfg(target_os = "macos")]
fn force_chrome(_win: &MainWindow, appearance: i32) {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{
        NSAppearance, NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSApplication,
    };

    thread_local! {
        static APPLIED: Cell<i32> = const { Cell::new(0) };
    }
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    if APPLIED.replace(appearance) == appearance {
        return;
    }
    let name = match appearance {
        1 => Some(unsafe { NSAppearanceNameAqua }),
        2 => Some(unsafe { NSAppearanceNameDarkAqua }),
        _ => None,
    };
    let forced = name.and_then(NSAppearance::appearanceNamed);
    NSApplication::sharedApplication(mtm).setAppearance(forced.as_deref());
}

/// Not `effectiveAppearance`, which reports the forced value.
#[cfg(target_os = "macos")]
fn os_dark() -> Option<bool> {
    use objc2_foundation::{NSUserDefaults, ns_string};

    let style =
        NSUserDefaults::standardUserDefaults().stringForKey(ns_string!("AppleInterfaceStyle"));
    Some(style.is_some_and(|s| s.to_string() == "Dark"))
}

/// Title bar only: Slint themes the menu bar from OS theme events, which this does not raise.
#[cfg(windows)]
fn force_chrome(win: &MainWindow, appearance: i32) {
    use slint::winit_030::WinitWindowAccessor;
    use slint::winit_030::winit::window::Theme as WinTheme;

    thread_local! {
        static APPLIED: Cell<i32> = const { Cell::new(0) };
    }
    let theme = match appearance {
        1 => Some(WinTheme::Light),
        2 => Some(WinTheme::Dark),
        _ => None,
    };
    // Repeated while forced, because winit lets an OS theme change override it.
    if theme.is_none() && APPLIED.get() == 0 {
        return;
    }
    let done = win.window().with_winit_window(|w| w.set_theme(theme));
    if done.is_some() {
        APPLIED.set(appearance);
    }
}

#[cfg(windows)]
fn os_dark() -> Option<bool> {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    use windows::core::w;

    let mut light = 1u32;
    let mut size = size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut light).cast()),
            Some(&mut size),
        )
    };
    status.is_ok().then_some(light == 0)
}

#[cfg(not(any(target_os = "macos", windows)))]
fn force_chrome(_win: &MainWindow, _appearance: i32) {}

#[cfg(not(any(target_os = "macos", windows)))]
fn os_dark() -> Option<bool> {
    None
}
