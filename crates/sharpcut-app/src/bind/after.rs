use sharpcut_engine::settings::AfterMode;

/// The position in the "After finishing" dropdown.
pub fn index(mode: AfterMode) -> i32 {
    match mode {
        AfterMode::Keep => 0,
        AfterMode::SaveList => 1,
        AfterMode::Delete => 2,
    }
}

pub fn mode(index: i32) -> AfterMode {
    match index {
        1 => AfterMode::SaveList,
        2 => AfterMode::Delete,
        _ => AfterMode::Keep,
    }
}
