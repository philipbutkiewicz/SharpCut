//! Desktop services over D-Bus: the colour scheme from the settings portal and the file manager.

use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::atomic::{AtomicU8, Ordering};
use std::thread;

use zbus::blocking::proxy::SignalIterator;
use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::OwnedValue;

use crate::bind::export_progress::reveal_command;

const SCHEME: (&str, &str) = ("org.freedesktop.appearance", "color-scheme");

/// 0 not read yet, 1 light, 2 dark.
static OS_SCHEME: AtomicU8 = AtomicU8::new(0);

pub fn os_dark() -> Option<bool> {
    match OS_SCHEME.load(Ordering::Relaxed) {
        0 => None,
        scheme => Some(scheme == 2),
    }
}

/// Keeps `os_dark` current and calls `changed` after each value, on a thread of its own.
pub fn watch_scheme(changed: impl Fn() + Send + 'static) {
    thread::spawn(move || {
        let publish = |dark: bool| {
            OS_SCHEME.store(if dark { 2 } else { 1 }, Ordering::Relaxed);
            changed();
        };
        let Ok((dark, changes)) = read_and_subscribe() else {
            return publish(false);
        };
        publish(dark);
        for message in changes {
            if let Ok((_, _, value)) = message.body().deserialize::<(String, String, OwnedValue)>()
            {
                publish(is_dark(&value));
            }
        }
    });
}

fn read_and_subscribe() -> zbus::Result<(bool, SignalIterator<'static>)> {
    let portal = Proxy::new(
        &Connection::session()?,
        "org.freedesktop.portal.Desktop",
        "/org/freedesktop/portal/desktop",
        "org.freedesktop.portal.Settings",
    )?;
    // Before the read, so no change falls in between.
    let changes =
        portal.receive_signal_with_args("SettingChanged", &[(0, SCHEME.0), (1, SCHEME.1)])?;
    // Portals before 1.15 only have `Read`.
    let value: OwnedValue = portal
        .call("ReadOne", &SCHEME)
        .or_else(|_| portal.call("Read", &SCHEME))?;
    Ok((is_dark(&value), changes))
}

/// 1 is dark, 2 light and 0 no preference, which is what GNOME reports for light.
fn is_dark(value: &OwnedValue) -> bool {
    value.downcast_ref::<u32>() == Ok(1)
}

/// Tells the AppImage's AppRun that the start worked. It reads our stderr until then and passes its
/// own as descriptor 3.
pub fn window_is_up() {
    let Some(mark) = std::env::var_os("SHARPCUT_WINDOW_MARK") else {
        return;
    };
    // A child that inherited the variable finds the mark and leaves its descriptors alone.
    if std::fs::File::create_new(mark).is_ok() {
        // SAFETY: takes no pointers; AppRun opened 3 for this.
        unsafe {
            if libc::dup2(3, 2) == 2 {
                libc::close(3);
            }
        }
    }
}

/// Selects the file in the file manager; without one on the bus, opens its folder.
pub fn show_in_folder(path: &Path) {
    let path = path.to_path_buf();
    thread::spawn(move || {
        if show_item(&path).is_err()
            && let Ok(mut child) = reveal_command(&path).spawn()
        {
            let _ = child.wait();
        }
    });
}

fn show_item(path: &Path) -> zbus::Result<()> {
    Proxy::new(
        &Connection::session()?,
        "org.freedesktop.FileManager1",
        "/org/freedesktop/FileManager1",
        "org.freedesktop.FileManager1",
    )?
    .call("ShowItems", &(vec![file_uri(path)], ""))
}

/// The portal matches file dialog patterns case-sensitively: `mp4` becomes `[mM][pP]4`.
pub fn any_case(extension: &str) -> String {
    extension
        .chars()
        .map(|c| match c {
            'a'..='z' | 'A'..='Z' => {
                format!("[{}{}]", c.to_ascii_lowercase(), c.to_ascii_uppercase())
            }
            _ => c.into(),
        })
        .collect()
}

fn file_uri(path: &Path) -> String {
    let mut uri = String::from("file://");
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"/-._~".contains(&b) {
            uri.push(b.into());
        } else {
            uri.push_str(&format!("%{b:02X}"));
        }
    }
    uri
}

#[cfg(test)]
mod tests {
    use zbus::zvariant::Value;

    use super::*;

    fn value(v: Value) -> OwnedValue {
        v.try_to_owned().unwrap()
    }

    #[test]
    fn only_an_explicit_dark_preference_is_dark() {
        assert!(is_dark(&value(Value::U32(1))));
        assert!(!is_dark(&value(Value::U32(0))));
        assert!(!is_dark(&value(Value::U32(2))));
        assert!(!is_dark(&value(Value::from("dark"))));
    }

    #[test]
    fn the_value_of_an_old_portal_is_wrapped_twice() {
        let wrapped = Value::Value(Box::new(Value::U32(1)));
        assert!(is_dark(&value(wrapped)));
    }

    #[test]
    fn a_dialog_filter_matches_any_case() {
        assert_eq!(any_case("mp4"), "[mM][pP]4");
        assert_eq!(any_case("*"), "*");
    }

    #[test]
    fn a_path_becomes_an_escaped_uri() {
        assert_eq!(
            file_uri(Path::new("/out/clip-1.mp4")),
            "file:///out/clip-1.mp4"
        );
        assert_eq!(
            file_uri(Path::new("/a b/50%#1?ü.mp4")),
            "file:///a%20b/50%25%231%3F%C3%BC.mp4"
        );
    }
}
