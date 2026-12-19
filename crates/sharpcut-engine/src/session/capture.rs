use std::thread;

use super::*;
use crate::capture::{self, CaptureJob};

impl Controller {
    pub(super) fn capture_frame(&mut self) {
        let busy = if self.indexing {
            MessageKey::SessionBusyOpening
        } else {
            MessageKey::EditNoVideo
        };
        let shown = (self.player_open && self.editor().is_some())
            .then(|| self.player.frame_on_screen())
            .flatten();
        let at = match shown {
            Some(s) if !s.at_end => s.pts,
            _ => self.playhead(),
        };
        let Some(l) = self.loaded.as_ref() else {
            return self.reject(busy);
        };
        let Some(e) = l.editor.as_ref() else {
            return self.reject(busy);
        };
        let Some((id, local)) = e.resolve(at) else {
            return self.reject(MessageKey::EditNoVideo);
        };
        let source = e
            .clips()
            .iter()
            .position(|c| c.id == id)
            .and_then(|i| l.project.clips.get(i))
            .map(|c| c.path.clone());
        let Some(source) = source else {
            return self.reject(busy);
        };
        let mut export = self.settings.export.clone();
        export.working_folder = self.working_folder().path;
        let job = CaptureJob {
            dir: capture::output_dir(&source, &export),
            format: self.settings.export.capture_format,
            at: local,
            source,
        };
        let tx = self.tx.clone();
        thread::spawn(move || {
            let _ = tx.send(Msg::Captured(capture::capture(&job)));
        });
    }

    pub(super) fn captured(&mut self, result: Result<PathBuf, MessageKey>) {
        match result {
            Ok(path) => self.emit(SessionEvent::Captured(path)),
            Err(k) => self.reject(k),
        }
    }
}
