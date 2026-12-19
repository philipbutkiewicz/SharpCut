use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use sharpcut_media::thumb::ThumbDecoder;
use sharpcut_media::{Demuxer, Packet, StreamKind, Timestamp};
use sharpcut_previews::{ScPreview, choose_frames_per_minute};

use super::{
    Ctx, FileData, MICROS, Opened, SAVE_EVERY, THUMB_HEIGHT, THUMBS_PER_MINUTE, lock, open_file,
    order, read, save_as, slot_range, wave,
};

/// Packets read while looking for the key frame after a seek.
const SEARCH_PACKETS: usize = 2000;

pub(super) struct Plan {
    file: usize,
    opened: Opened,
    fpm: u32,
    order: Vec<usize>,
    saved: Instant,
    dirty: bool,
}

pub(super) fn run(ctx: &Ctx) {
    let mut plans = Vec::new();
    let mut sequential = Vec::new();
    for (i, file) in ctx.files.iter().enumerate() {
        if !ctx.yield_to_user(false) {
            break;
        }
        let Some(opened) = open_file(ctx, file) else {
            continue;
        };
        let mut plan = plan(ctx, file, i, opened);
        if !plan.opened.seekable {
            sequential.push(plan);
            continue;
        }
        if ctx.config.thumbnails {
            fill(ctx, &mut plan, order::COARSE);
        }
        plans.push(plan);
    }
    if ctx.config.thumbnails {
        for plan in &mut plans {
            fill(ctx, plan, usize::MAX);
        }
    }
    for plan in &mut sequential {
        read_through(ctx, plan);
    }
    for plan in plans.iter_mut().chain(&mut sequential) {
        save(ctx, plan);
    }
    ctx.evict();
}

pub(super) fn plan(ctx: &Ctx, file: &FileData, index: usize, opened: Opened) -> Plan {
    let seconds = opened.duration_us as f64 / 1e6;
    let fpm = choose_frames_per_minute(THUMBS_PER_MINUTE, seconds, 6);
    let spacing_us = i64::from(60_000_000 / fpm);
    let slots = ((opened.duration_us - 1) / spacing_us + 1) as usize;
    let mut thumbs = lock(&file.thumbs);
    if thumbs.frames.len() != slots || thumbs.spacing_us != spacing_us {
        thumbs.spacing_us = spacing_us;
        thumbs.frames = vec![None; slots];
    }
    if ctx.config.thumbnails {
        let path = ctx.cache.root().join(format!("{}.scpreview", opened.key));
        if let Ok(saved) = ScPreview::read(&path)
            && saved.frames_per_minute == fpm
            && saved.frames.len() == slots
        {
            for (slot, frame) in thumbs.frames.iter_mut().zip(saved.frames) {
                if slot.is_none() && !frame.is_empty() {
                    *slot = Some(Arc::new(frame));
                }
            }
            ctx.cache.touch(&path);
            ctx.changed();
        }
    }
    Plan {
        file: index,
        opened,
        fpm,
        order: order::coarse_order(slots),
        saved: Instant::now(),
        dirty: false,
    }
}

fn save(ctx: &Ctx, plan: &mut Plan) {
    plan.saved = Instant::now();
    if !std::mem::take(&mut plan.dirty) || *lock(&ctx.files[plan.file].key) != plan.opened.key {
        return;
    }
    let frames = lock(&ctx.files[plan.file].thumbs)
        .frames
        .iter()
        .map(|f| f.as_ref().map(|f| f.to_vec()).unwrap_or_default())
        .collect();
    let preview = ScPreview {
        frames_per_minute: plan.fpm,
        frames,
    };
    let path = ctx
        .cache
        .root()
        .join(format!("{}.scpreview", plan.opened.key));
    save_as(&ctx.cache, &path, |tmp| preview.write(tmp).is_ok());
}

fn store(ctx: &Ctx, plan: &mut Plan, slot: usize, jpeg: Arc<Vec<u8>>) {
    if let Some(s) = lock(&ctx.files[plan.file].thumbs).frames.get_mut(slot) {
        *s = Some(jpeg);
    }
    plan.dirty = true;
    ctx.changed();
    if plan.saved.elapsed() >= save_interval(plan.order.len()) {
        save(ctx, plan);
    }
}

fn open_video(path: &Path) -> Option<Demuxer> {
    let mut d = Demuxer::open(path, Some(usize::MAX)).ok()?;
    d.keep_only(StreamKind::Video);
    Some(d)
}

fn keyframe_at(demuxer: &mut Demuxer, path: &Path, at: Timestamp) -> Option<Packet> {
    // MPEG-TS refuses seeks near its start: read from the beginning instead.
    if demuxer.seek_to_keyframe(at).is_err() {
        *demuxer = open_video(path)?;
    }
    for _ in 0..SEARCH_PACKETS {
        let packet = demuxer.read().ok()??;
        if packet.kind == StreamKind::Video && packet.keyframe {
            return Some(packet);
        }
    }
    None
}

pub(super) fn same_picture(last: Option<Timestamp>, now: Option<Timestamp>) -> bool {
    now.is_some() && last == now
}

/// The whole file is rewritten each time, so a long one is saved less often.
pub(super) fn save_interval(slots: usize) -> Duration {
    SAVE_EVERY * (1 + (slots / 288) as u32)
}

/// Seeks to `count` missing slots at most, coarse ones first.
pub(super) fn fill(ctx: &Ctx, plan: &mut Plan, count: usize) {
    let file = &ctx.files[plan.file];
    let Some(mut demuxer) = open_video(&file.path) else {
        return;
    };
    let Ok(mut decoder) = ThumbDecoder::new(demuxer.video_parameters(), THUMB_HEIGHT) else {
        return;
    };
    let start = plan.opened.start.rescale(MICROS).pts;
    let mut last: Option<(Option<Timestamp>, Arc<Vec<u8>>)> = None;
    for _ in 0..count {
        if !ctx.yield_to_user(false) {
            return;
        }
        let (spacing, slot) = {
            let t = lock(&file.thumbs);
            let view = slot_range(ctx.view_of(plan.file), t.spacing_us);
            (
                t.spacing_us,
                order::next(&plan.order, &view, |i| {
                    t.frames.get(i).is_some_and(|f| f.is_none())
                }),
            )
        };
        let Some(slot) = slot else { return };
        let at = Timestamp::new(start + slot as i64 * spacing, MICROS);
        let earlier = Timestamp::new(at.pts - spacing, MICROS);
        let jpeg = keyframe_at(&mut demuxer, &file.path, at)
            .or_else(|| keyframe_at(&mut demuxer, &file.path, earlier))
            .and_then(|packet| {
                let time = packet.pts.or(packet.dts);
                match &last {
                    Some((t, jpeg)) if same_picture(*t, time) => Some(jpeg.clone()),
                    _ => {
                        let jpeg = Arc::new(decoder.jpeg(packet).ok()?);
                        last = Some((time, jpeg.clone()));
                        Some(jpeg)
                    }
                }
            })
            .unwrap_or_default();
        store(ctx, plan, slot, jpeg);
    }
}

/// One pass over a file that cannot seek, making thumbnails and peaks together.
pub(super) fn read_through(ctx: &Ctx, plan: &mut Plan) {
    let file = ctx.files[plan.file].clone();
    let mut peaks = ctx
        .config
        .waveform
        .then(|| wave::Pass::new(ctx, plan.file, &plan.opened))
        .flatten();
    let thumbs_missing = ctx.config.thumbnails && lock(&file.thumbs).frames.contains(&None);
    if !thumbs_missing && peaks.is_none() {
        return;
    }
    let Ok(mut demuxer) = Demuxer::open(&file.path, peaks.as_ref().map(|p| p.track)) else {
        return;
    };
    let mut decoder = ThumbDecoder::new(demuxer.video_parameters(), THUMB_HEIGHT).ok();
    let start = plan.opened.start.rescale(MICROS).pts;
    let spacing = lock(&file.thumbs).spacing_us.max(1);
    let mut held: Option<Packet> = None;
    let mut next = 0usize;
    // The key frame before `until` stands for every slot up to it.
    let mut emit = |ctx: &Ctx, plan: &mut Plan, held: Option<Packet>, until: i64| {
        let slots = lock(&file.thumbs).frames.len();
        let end = ((until.max(0) as u64).div_ceil(spacing as u64) as usize).min(slots);
        if next >= end {
            return;
        }
        let needed = lock(&file.thumbs)
            .frames
            .get(next..end)
            .is_some_and(|f| f.contains(&None));
        let jpeg = held
            .filter(|_| needed && ctx.config.thumbnails)
            .and_then(|p| decoder.as_mut()?.jpeg(p).ok())
            .map(Arc::new);
        if let Some(jpeg) = jpeg {
            for slot in next..end {
                store(ctx, plan, slot, jpeg.clone());
            }
        }
        next = end;
    };
    let mut count = 0u32;
    loop {
        if count.is_multiple_of(32) && !ctx.yield_to_user(true) {
            break;
        }
        count = count.wrapping_add(1);
        let packet = match read(&mut demuxer) {
            Ok(Some(packet)) => packet,
            Ok(None) => {
                emit(ctx, plan, held.take(), i64::MAX);
                if let Some(p) = &mut peaks {
                    p.finish(ctx);
                }
                break;
            }
            // Only what was decoded is kept; the rest is made on a later open.
            Err(_) => break,
        };
        match packet.kind {
            StreamKind::Video if packet.keyframe => {
                let Some(t) = packet.pts.or(packet.dts) else {
                    continue;
                };
                emit(
                    ctx,
                    plan,
                    held.take(),
                    t.rescale(MICROS).pts.saturating_sub(start),
                );
                held = Some(packet);
            }
            StreamKind::Video => {}
            StreamKind::Audio => {
                if let Some(p) = &mut peaks {
                    p.packet(ctx, packet);
                }
            }
        }
    }
    if let Some(p) = &mut peaks {
        p.save(ctx);
    }
}
