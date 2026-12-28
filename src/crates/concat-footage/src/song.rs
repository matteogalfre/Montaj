// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

//! A file's beats as a project keeps them and as a clip of it plays them:
//! heard once, held in the project's cache, and read by the edits to the
//! beat of the desktop and of the phone. See `concat_speech::beats` for the
//! listening.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use concat_core::Halt;
use concat_doc::model::{BeatMarks, Content, Item, TimeMap};
use concat_speech::beats::{Beats, VERSION};

/// The cache entry: named by the path, and the file's size and change time
/// so a file replaced in place is heard again, and the analysis version so
/// a better one is too.
fn cache_file(project: &str, path: &str) -> Option<PathBuf> {
    let meta = std::fs::metadata(path).ok()?;
    let changed = meta
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |since| since.as_secs());
    let key = format!(
        "{:016x}-{}-{changed}-v{VERSION}.beats",
        concat_host::media::fnv1a(path.as_bytes()),
        meta.len()
    );
    concat_host::media::artwork_file(project, &key).ok()
}

/// `path`'s beats, when `project` has heard them already.
pub fn held(project: &str, path: &str) -> Option<Beats> {
    Beats::decode(&std::fs::read(cache_file(project, path)?).ok()?)
}

/// `path`'s beats: from `project`'s cache, or listened to now and kept
/// there.
pub fn hear(
    project: &str,
    path: &str,
    cancel: &AtomicBool,
    progress: impl FnMut(f32),
) -> Result<Beats, Halt> {
    if let Some(beats) = held(project, path) {
        return Ok(beats);
    }
    let begun = std::time::Instant::now();
    let beats = concat_speech::beats::analyse_file(Path::new(path), None, cancel, progress)?;
    log::info!(
        "beats: heard in {}: {} beats, {}",
        concat_log::span(begun.elapsed()),
        beats.beats.len(),
        beats
            .tempo
            .map_or("no tempo".to_owned(), |tempo| format!("{tempo:.1} BPM"))
    );
    keep(project, path, &beats);
    Ok(beats)
}

/// Keeps `beats` as those of `path` in `project`'s cache, where it can be
/// written.
pub fn keep(project: &str, path: &str, beats: &Beats) {
    if let Some(file) = cache_file(project, path) {
        if let Some(parent) = file.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(file, beats.encode());
    }
}

/// `beats` of a file as a clip at `start` plays them: those from
/// `source_start` for `duration` timeline seconds at `speed`, in timeline
/// seconds, with whether each starts a bar.
pub fn placed(
    beats: &Beats,
    start: f64,
    source_start: f64,
    duration: f64,
    speed: f64,
) -> Vec<(f64, bool)> {
    let to = source_start + duration * speed;
    beats
        .beats
        .iter()
        .filter(|beat| beat.time >= source_start && beat.time < to)
        .map(|beat| (start + (beat.time - source_start) / speed, beat.downbeat))
        .collect()
}

/// `beats` of a file as `item` plays them; none for one that plays
/// backwards or along a speed curve, whose beats would be marked in the
/// wrong place.
pub fn of_item(beats: &Beats, item: &Item) -> Vec<(f64, bool)> {
    let Content::Media(cut) = &item.content else {
        return Vec::new();
    };
    let TimeMap::Linear { speed, .. } = &cut.time else {
        return Vec::new();
    };
    let speed = speed.display();
    let Some(from) = cut.time.source_of(item.offset) else {
        return Vec::new();
    };
    if speed <= 0.0 {
        return Vec::new();
    }
    placed(
        beats,
        item.start.display_seconds(),
        from.display_seconds(),
        item.len.dur().display_seconds(),
        speed,
    )
}

/// The beats Marks asks for of `placed`: all (as the zoom has room for,
/// or every one), every second beat counted from each bar's first, or the
/// bars' first beats.
pub fn chosen(placed: &[(f64, bool)], marks: &BeatMarks) -> Vec<(f64, bool)> {
    match marks {
        BeatMarks::Second => {
            let mut since_bar = 0usize;
            placed
                .iter()
                .filter(|(_, bar)| {
                    since_bar = if *bar { 0 } else { since_bar + 1 };
                    since_bar.is_multiple_of(2)
                })
                .copied()
                .collect()
        }
        BeatMarks::Bar => placed.iter().filter(|(_, bar)| *bar).copied().collect(),
        _ => placed.to_vec(),
    }
}
