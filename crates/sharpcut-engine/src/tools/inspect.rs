//! Reads the headers of a tool input.

use std::io::ErrorKind;
use std::path::Path;

use sharpcut_media::export::StreamType;
use sharpcut_media::export::containers::all_containers;
use sharpcut_media::export::splice::choose_encoder;
use sharpcut_media::export::streams::{SourceStream, probe_streams};
use sharpcut_media::probe;
use sharpcut_media::remote::{self, Credentials, RemoteError};

use super::{InputInfo, InspectError};
use crate::export::planner::{
    AudioParams, OtherParams, StreamParams, VideoParams, unsupported_containers,
};
use crate::messages::MessageKey;
use crate::store::MediaIdentity;

/// A URL may carry a login and a query. Network and disk: call from a worker.
/// An opened URL stays open.
pub fn inspect(
    id: u64,
    path: &Path,
    login: Option<Credentials>,
) -> Result<InputInfo, InspectError> {
    if !remote::is_remote(path) {
        return read(id, path).map_err(InspectError::Failed);
    }
    let (url, inline) = remote::parse_url(&path.to_string_lossy())
        .map_err(|_| InspectError::Failed(MessageKey::UrlUnsupported))?;
    remote::approve(&url);
    let login = login.or(inline);
    let had_login = login.is_some();
    let was_open = remote::source(&url).is_some();
    remote::open(&url, login).map_err(|e| match e {
        RemoteError::Auth => InspectError::Login { failed: had_login },
        RemoteError::Confirm => InspectError::Confirm,
        e => InspectError::Failed(e.into()),
    })?;
    read(id, &url).map_err(|k| {
        let error = remote::take_error();
        // Another user of the address keeps its source.
        if !was_open {
            remote::release(&url);
        }
        InspectError::Failed(error.map_or(k, MessageKey::from))
    })
}

fn read(id: u64, path: &Path) -> Result<InputInfo, MessageKey> {
    // Taken first: a file replaced while it is read must count as changed.
    let identity = MediaIdentity::of(path).map_err(|e| match e.kind() {
        ErrorKind::NotFound => MessageKey::MediaNotFound,
        ErrorKind::PermissionDenied => MessageKey::MediaNoPermission,
        _ => MessageKey::MediaOpen,
    })?;
    let media = probe(path)?;
    let streams = probe_streams(path)?;
    let main_video = media.video.as_ref().map(|v| v.index);
    Ok(InputInfo {
        id,
        path: path.to_path_buf(),
        name: remote::name(path)
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        size: identity.size,
        mtime_ms: identity.mtime_unix_ms,
        stamp: remote::stamp(path),
        params: stream_params(main_video, &streams),
        media,
        streams,
    })
}

/// Shared with export's scan.
pub(crate) fn stream_params(main_video: Option<usize>, streams: &[SourceStream]) -> StreamParams {
    let mut out = StreamParams::default();
    for s in streams {
        let unsupported_in = unsupported_containers(s.kind, &s.params);
        let (stream, codec) = (s.index, s.codec.clone());
        match s.kind {
            StreamType::Video if Some(s.index) == main_video => {
                out.video = Some(VideoParams {
                    stream,
                    codec,
                    width: s.width,
                    height: s.height,
                    pix_fmt: s.pix_fmt.clone(),
                    frame_rate: (s.frame_rate.num.into(), s.frame_rate.den.into()),
                    extradata: s.extradata.clone(),
                    hdr: s.hdr,
                    display: s.display.clone(),
                    encoder: choose_encoder(&s.params).map(|c| c.encoder),
                    unsupported_in,
                });
            }
            StreamType::Audio => out.audio.push(AudioParams {
                stream,
                codec,
                sample_rate: s.sample_rate,
                channels: s.channels,
                unsupported_in,
            }),
            kind => out.other.push(OtherParams {
                stream,
                kind,
                codec,
                // A second video track cannot be cut along: only dropping it works.
                unsupported_in: if kind == StreamType::Video {
                    all_containers().to_vec()
                } else {
                    unsupported_in
                },
            }),
        }
    }
    out
}
