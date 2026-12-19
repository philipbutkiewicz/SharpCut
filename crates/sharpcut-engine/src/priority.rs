//! Lowers the calling thread below the threads that serve the user.

#[cfg(target_os = "macos")]
pub(crate) fn lower() {
    // SAFETY: only changes the calling thread's scheduling class.
    unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_UTILITY, 0);
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
pub(crate) fn lower() {
    // SAFETY: plain system call; on Linux a niceness applies to the calling thread.
    unsafe {
        libc::nice(10);
    }
}

#[cfg(windows)]
pub(crate) fn lower() {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_LOWEST,
    };
    // SAFETY: the pseudo handle of the current thread is always valid.
    unsafe {
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST);
    }
}

/// Back to normal for work that has the machine to itself, or down again.
#[cfg(target_os = "macos")]
pub(crate) fn set(low: bool) {
    let class = if low {
        libc::qos_class_t::QOS_CLASS_UTILITY
    } else {
        libc::qos_class_t::QOS_CLASS_DEFAULT
    };
    // SAFETY: only changes the calling thread's scheduling class.
    unsafe {
        libc::pthread_set_qos_class_self_np(class, 0);
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
pub(crate) fn set(low: bool) {
    if low {
        lower();
    }
}

#[cfg(windows)]
pub(crate) fn set(low: bool) {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_NORMAL,
    };
    if low {
        lower();
    } else {
        // SAFETY: the pseudo handle of the current thread is always valid.
        unsafe {
            SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_NORMAL);
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    fn class() -> u32 {
        let mut c = libc::qos_class_t::QOS_CLASS_UNSPECIFIED;
        let mut rel = 0;
        // SAFETY: reads the calling thread's class into the two locals.
        unsafe { libc::pthread_get_qos_class_np(libc::pthread_self(), &mut c, &mut rel) };
        c as u32
    }

    #[test]
    fn a_lowered_thread_can_come_back_up() {
        std::thread::spawn(|| {
            super::lower();
            assert_eq!(class(), libc::qos_class_t::QOS_CLASS_UTILITY as u32);
            super::set(false);
            assert_eq!(class(), libc::qos_class_t::QOS_CLASS_DEFAULT as u32);
            super::set(true);
            assert_eq!(class(), libc::qos_class_t::QOS_CLASS_UTILITY as u32);
        })
        .join()
        .unwrap();
    }
}
