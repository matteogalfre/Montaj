// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

//! Edits to the beat of a song, and the masks a cutout is drawn with: what
//! the window does on its own threads, as requests and jobs.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use concat_core::Halt;
use concat_doc::commands::{Command as DocCommand, Edge, ItemPatch, MIN_LEN};
use concat_doc::model::{self as dm, Item, ItemId, LaneId, Model};
use concat_doc::{Rate, Snap, Tick, TickDur, TickLen};
use concat_footage::{beat_edit, song};
use concat_host::cutout::{self, Cutouts};

use super::{Api, facts, halt_error};
use crate::message::{ApiError, EditorView, ErrorCode, Event, Started};
use crate::wire::BeatMarks;

/// How long a song that stops with its pictures takes to fade out.
const FADE: f64 = 1.5;

/// The running search for masks: its job and what stops it.
#[derive(Default)]
pub(crate) struct MaskJob(Option<(String, Arc<AtomicBool>)>);

/// A song on the timeline, read for an edit to its beats.
struct Song {
    id: ItemId,
    lane: LaneId,
    start: Tick,
    end: Tick,
    /// Its beats on the timeline, and whether each starts a bar.
    beats: Vec<(f64, bool)>,
    rate: Rate,
}

fn marks_of(marks: BeatMarks) -> dm::BeatMarks {
    match marks {
        BeatMarks::Zoom => dm::BeatMarks::Zoom,
        BeatMarks::Every => dm::BeatMarks::Every,
        BeatMarks::Second => dm::BeatMarks::Second,
        BeatMarks::Bar => dm::BeatMarks::Bar,
    }
}

fn tick(seconds: f64) -> Tick {
    Tick::from_display_seconds(seconds).unwrap_or(Tick::ZERO)
}

/// Whether `item` is a picture out of the bin.
fn is_picture(document: &Model, item: &Item) -> bool {
    let dm::Content::Media(cut) = &item.content else {
        return false;
    };
    !matches!(cut.take, dm::Take::Sound)
        && document
            .media
            .get(cut.media)
            .is_some_and(|file| matches!(file.kind, dm::MediaKind::Video | dm::MediaKind::Image))
}

/// The items of the timeline showing.
fn showing(document: &Model) -> Vec<(ItemId, Arc<Item>)> {
    let on = document.view.showing;
    document
        .items
        .iter()
        .filter(|(_, item)| {
            document
                .lanes
                .get(item.lane)
                .is_some_and(|lane| Some(lane.sequence) == on)
        })
        .map(|(id, item)| (id, Arc::clone(item)))
        .collect()
}

impl Api {
    /// [`crate::Request::BeatsFind`].
    pub(crate) fn find_beats(&mut self, path: &str, media_id: &str) -> Result<Started, ApiError> {
        let (file, project) = {
            let session = self.session(path)?;
            let document = session.document();
            let file = media_id
                .parse()
                .ok()
                .and_then(|id| document.media.get(id))
                .map(|media| media.path.clone())
                .ok_or_else(|| ApiError::invalid(format!("no file {media_id} in the bin")))?;
            (file, session.path().to_owned())
        };
        let started = Started {
            job: self.jobs.mint(),
            path: project.clone(),
            output: String::new(),
        };
        let job = started.job.clone();
        let media_id = media_id.to_owned();
        let events = Arc::clone(&self.events);
        self.background(
            started,
            "beats",
            move || {
                let mut last = 0.0f32;
                let heard = song::hear(&project, &file, &AtomicBool::new(false), |fraction| {
                    if fraction - last >= 0.01 {
                        last = fraction;
                        events(Event::BeatsProgress {
                            job: job.clone(),
                            path: project.clone(),
                            fraction,
                        });
                    }
                });
                match heard {
                    Ok(beats) => Event::BeatsDone {
                        job,
                        path: project,
                        media_id,
                        tempo: beats.tempo,
                        bars: (0..beats.beats.len())
                            .filter(|at| beats.beats[*at].downbeat)
                            .collect(),
                        beats: beats.beats.iter().map(|beat| beat.time).collect(),
                    },
                    Err(halt) => Event::BeatsFailed {
                        job,
                        path: project,
                        error: halt_error(halt, "The listening was cancelled"),
                    },
                }
            },
            |job, path, error| Event::BeatsFailed { job, path, error },
        )
    }

    /// The song `clip_id` is, with its beats, which must have been heard.
    fn song(&self, path: &str, clip_id: &str) -> Result<Song, ApiError> {
        let session = self.session(path)?;
        let document = session.document();
        let id = facts(&document, clip_id)?.id;
        let item = document
            .items
            .get(id)
            .ok_or_else(|| ApiError::invalid(format!("no clip {clip_id} on the timeline")))?;
        let dm::Content::Media(cut) = &item.content else {
            return Err(ApiError::invalid(format!("clip {clip_id} has no sound")));
        };
        let file = document
            .media
            .get(cut.media)
            .ok_or_else(|| ApiError::invalid(format!("clip {clip_id} has no file")))?;
        let beats = song::held(session.path(), &file.path)
            .ok_or_else(|| ApiError::invalid("the song's beats are not found yet: beats.find"))?;
        let beats = song::of_item(&beats, item);
        if beats.is_empty() {
            return Err(ApiError::invalid(
                "no beat to follow: none was heard, or the song plays along a speed curve",
            ));
        }
        let rate = document
            .lanes
            .get(item.lane)
            .and_then(|lane| document.sequences.get(lane.sequence))
            .map_or(Rate::FPS_30, |sequence| sequence.frame.rate);
        Ok(Song {
            id,
            lane: item.lane,
            start: item.start,
            end: item.start + item.len,
            beats,
            rate,
        })
    }

    /// [`crate::Request::BeatsCut`].
    pub(crate) fn cut_on_beats(
        &mut self,
        path: &str,
        clip_id: &str,
        marks: BeatMarks,
    ) -> Result<EditorView, ApiError> {
        let song = self.song(path, clip_id)?;
        let document = self.session(path)?.document();
        let targets: Vec<(ItemId, Tick, Tick)> = showing(&document)
            .into_iter()
            .filter(|(id, item)| *id != song.id && item.lane != song.lane)
            .filter(|(_, item)| is_picture(&document, item))
            .map(|(id, item)| (id, item.start, item.start + item.len))
            .filter(|(_, start, end)| *start < song.end && song.start < *end)
            .collect();
        // Latest first: a split keeps the clip's id on its head, so each
        // earlier cut finds the same clip still under it.
        let mut commands = Vec::new();
        for (time, _) in song::chosen(&song.beats, &marks_of(marks)).iter().rev() {
            let beat = tick(*time);
            let at = song.rate.snap(beat, Snap::Nearest).unwrap_or(beat);
            let items: Vec<ItemId> = targets
                .iter()
                .filter(|(_, start, end)| at > *start + MIN_LEN && at + MIN_LEN < *end)
                .map(|(id, _, _)| *id)
                .collect();
            if !items.is_empty() {
                commands.push(DocCommand::SplitClips { items, at });
            }
        }
        if commands.is_empty() {
            return Err(ApiError::invalid("no picture over the song to cut"));
        }
        self.apply_doc(path, DocCommand::Batch { commands })
    }

    /// [`crate::Request::BeatsArrange`].
    pub(crate) fn arrange_on_beats(
        &mut self,
        path: &str,
        clip_id: &str,
        marks: BeatMarks,
        fit: bool,
        at_least: Option<f64>,
    ) -> Result<EditorView, ApiError> {
        let song = self.song(path, clip_id)?;
        let document = self.session(path)?.document();
        let mut tracks: BTreeMap<LaneId, Vec<(ItemId, Tick, TickLen)>> = BTreeMap::new();
        for (id, item) in showing(&document) {
            if item.lane != song.lane && is_picture(&document, &item) {
                tracks
                    .entry(item.lane)
                    .or_default()
                    .push((id, item.start, item.len));
            }
        }
        let mut clips = tracks
            .into_values()
            .max_by_key(|clips| {
                let whole = clips.iter().map(|(_, _, len)| len.get()).sum::<i64>();
                (whole, clips.len())
            })
            .ok_or_else(|| ApiError::invalid("no picture to lay over the song"))?;
        clips.sort_by_key(|(_, start, _)| *start);
        let clips: Vec<(ItemId, TickLen)> =
            clips.into_iter().map(|(id, _, len)| (id, len)).collect();
        let ticks = |beats: &[(f64, bool)]| -> Vec<beat_edit::Beat> {
            beats.iter().map(|(at, bar)| (tick(*at), *bar)).collect()
        };
        let beats = ticks(&song.beats);
        let changes: Vec<Tick> = match marks {
            BeatMarks::Zoom => beat_edit::paced(&beats, clips.len()),
            marks => ticks(&song::chosen(&song.beats, &marks_of(marks)))
                .into_iter()
                .map(|(at, _)| at)
                .collect(),
        };
        let within = (song.start, song.end);
        let changes = match at_least {
            Some(least) => beat_edit::spaced(&beats, &changes, within, clips.len(), least),
            None => changes,
        };
        let mut commands = Vec::new();
        let pieces = if fit {
            let (pieces, over) = beat_edit::fit(&clips, &beats, &changes, within, song.rate);
            // Off first: they are in the way of the pieces. A clip's
            // detached sound goes with it.
            let gone: Vec<ItemId> = over
                .iter()
                .flat_map(|(id, _)| std::iter::once(*id).chain(document.items.index().tied_to(*id)))
                .collect();
            if !gone.is_empty() && !pieces.is_empty() {
                commands.push(DocCommand::RemoveClips {
                    items: gone,
                    ripple: false,
                });
            }
            pieces
        } else {
            beat_edit::lay(&clips, &beats, &changes, within, song.rate)
        };
        let Some(end) = pieces.iter().map(|piece| piece.start + piece.len).max() else {
            return Err(ApiError::invalid("no beat to change on"));
        };
        commands.push(DocCommand::LayPieces { pieces });
        if fit {
            if end < song.end {
                commands.push(DocCommand::TrimClip {
                    item: song.id,
                    edge: Edge::Tail,
                    delta: end - song.end,
                    ripple: false,
                });
            }
            commands.push(DocCommand::UpdateClip {
                item: song.id,
                patch: ItemPatch {
                    fade_out: TickDur::from_display_seconds(FADE),
                    ..ItemPatch::default()
                },
            });
        }
        self.apply_doc(path, DocCommand::Batch { commands })
    }

    /// [`crate::Request::CutoutFind`].
    pub(crate) fn find_masks(&mut self, path: &str) -> Result<Started, ApiError> {
        let (requests, project) = {
            let session = self.session(path)?;
            let project = session.path().to_owned();
            let requests: Vec<_> = Cutouts::requests(&session.document(), Path::new(&project))
                .into_iter()
                .filter(|(_, request)| Cutouts::outstanding(request) != 0)
                .collect();
            (requests, project)
        };
        let started = Started {
            job: self.jobs.mint(),
            path: project.clone(),
            output: String::new(),
        };
        let stop = Arc::new(AtomicBool::new(false));
        self.masks = MaskJob(Some((started.job.clone(), Arc::clone(&stop))));
        let job = started.job.clone();
        let events = Arc::clone(&self.events);
        let cutouts = Arc::clone(&self.cutouts);
        self.background(
            started,
            "cutout",
            move || {
                let mut found = Ok(());
                for (media_id, request) in &requests {
                    if stop.load(Ordering::Relaxed) {
                        found = Err(Halt::Cancelled);
                    }
                    if found.is_err() {
                        break;
                    }
                    let mut last = (false, -1.0f32);
                    let mut progress = |progress| {
                        // A stop asked for between two files reached none.
                        if stop.load(Ordering::Relaxed) {
                            cutouts.cancel();
                        }
                        let (fetching, fraction) = match progress {
                            cutout::Progress::Fetching { received, total } => {
                                (true, received as f32 / total.max(1) as f32)
                            }
                            cutout::Progress::Analysing(fraction) => (false, fraction),
                        };
                        if fetching != last.0 || fraction - last.1 >= 0.01 {
                            last = (fetching, fraction);
                            events(Event::CutoutProgress {
                                job: job.clone(),
                                path: project.clone(),
                                media_id: media_id.clone(),
                                fetching,
                                fraction,
                            });
                        }
                    };
                    found = cutouts.analyse(request, &mut progress).map(|_| ());
                }
                match found {
                    Ok(()) => Event::CutoutDone { job, path: project },
                    Err(halt) => Event::CutoutFailed {
                        job,
                        path: project,
                        error: halt_error(halt, "The cutout was cancelled"),
                    },
                }
            },
            |job, path, error| Event::CutoutFailed { job, path, error },
        )
    }

    /// [`crate::Request::CutoutCancel`].
    pub(crate) fn cancel_masks(&mut self, job: &str) -> Result<(), ApiError> {
        self.jobs.reap(&self.book);
        let running = self.jobs.running.iter().any(|(name, _)| name == job);
        match &self.masks.0 {
            Some((name, stop)) if running && name == job => {
                stop.store(true, Ordering::Relaxed);
                self.cutouts.cancel();
                Ok(())
            }
            _ => Err(ApiError::new(
                ErrorCode::NotFound,
                format!("no job {job} is running"),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{api, clips, err, ok, project, view};
    use crate::{Reply, Request};
    use concat_speech::beats::{Beat, Beats};
    use std::time::{Duration, Instant};

    fn secs(at: Tick) -> f64 {
        at.display_seconds()
    }

    /// A project with a silent song whose beats, one every half second,
    /// are already in its cache, and `stills` pictures in a row over it,
    /// `each` seconds long: the project, the song's clip and its file's id.
    fn montage(
        api: &mut Api,
        scratch: &tempfile::TempDir,
        stills: usize,
        each: f64,
    ) -> (String, String, String) {
        let path = project(api, scratch, "montage");
        let song = scratch.path().join("song.wav");
        silence(&song, 10);
        let song = song.to_string_lossy().into_owned();
        let picture = scratch.path().join("still.png");
        still(&picture);
        let picture = picture.to_string_lossy().into_owned();
        api.import(&path, &song).expect("the song reads");
        api.import(&path, &picture).expect("the still reads");
        let document = api.open_session(&path).expect("open").document();
        let id_of = |file: &str| {
            document
                .media
                .iter()
                .find(|(_, media)| media.path == file)
                .map(|(id, _)| id)
                .expect("in the bin")
        };
        let (song_id, still_id) = (id_of(&song), id_of(&picture));
        let sequence = document.view.showing.expect("a timeline");
        let lanes: Vec<LaneId> = document
            .lanes
            .index()
            .of(sequence)
            .map(|(id, _)| id)
            .collect();
        assert!(lanes.len() >= 2, "a lane each");
        let mut commands = vec![DocCommand::AddClip {
            media: song_id,
            lane: lanes[0],
            start: Tick::ZERO,
            ripple: false,
        }];
        for at in 0..stills {
            commands.push(DocCommand::AddClip {
                media: still_id,
                lane: lanes[1],
                start: tick(at as f64 * 20.0),
                ripple: false,
            });
        }
        api.apply_doc(&path, DocCommand::Batch { commands })
            .expect("placed");
        let trims = clips(api, &path)
            .into_iter()
            .filter(|(_, item)| item.lane == lanes[1])
            .map(|(id, item)| DocCommand::TrimClip {
                item: id,
                edge: Edge::Tail,
                delta: TickDur::from_display_seconds(each).expect("a length") - item.len.dur(),
                ripple: false,
            })
            .collect();
        api.apply_doc(&path, DocCommand::Batch { commands: trims })
            .expect("trimmed");
        let clip = clips(api, &path)
            .into_iter()
            .find(|(_, item)| item.lane == lanes[0])
            .map(|(id, _)| id.to_string())
            .expect("the song's clip");
        let beats = Beats {
            beats: (0..20)
                .map(|at| Beat {
                    time: at as f64 * 0.5,
                    confidence: 0.9,
                    downbeat: at % 4 == 0,
                })
                .collect(),
            tempo: Some(120.0),
            seconds: 10.0,
        };
        song::keep(&path, &song, &beats);
        (path, clip, song_id.to_string())
    }

    /// A small black picture.
    fn still(file: &Path) {
        let out = std::fs::File::create(file).expect("a file");
        let mut png = png::Encoder::new(out, 64, 36);
        png.set_color(png::ColorType::Rgb);
        png.write_header()
            .and_then(|mut writer| writer.write_image_data(&[0; 64 * 36 * 3]))
            .expect("the still is written");
    }

    /// A mono WAV of nothing, `seconds` long.
    fn silence(file: &Path, seconds: u32) {
        let (rate, size) = (8000u32, 8000 * seconds * 2);
        let mut out = Vec::new();
        out.extend(b"RIFF");
        out.extend((36 + size).to_le_bytes());
        out.extend(b"WAVEfmt ");
        out.extend(16u32.to_le_bytes());
        out.extend(1u16.to_le_bytes());
        out.extend(1u16.to_le_bytes());
        out.extend(rate.to_le_bytes());
        out.extend((rate * 2).to_le_bytes());
        out.extend(2u16.to_le_bytes());
        out.extend(16u16.to_le_bytes());
        out.extend(b"data");
        out.extend(size.to_le_bytes());
        out.resize(out.len() + size as usize, 0);
        std::fs::write(file, out).expect("the song is written");
    }

    /// The event a job ends with.
    fn ended(events: &std::sync::Mutex<Vec<Event>>, job: &str) -> Event {
        let since = Instant::now();
        while since.elapsed() < Duration::from_secs(20) {
            let over = events
                .lock()
                .expect("events")
                .iter()
                .find(|event| {
                    event.job() == job
                        && !matches!(
                            event,
                            Event::BeatsProgress { .. } | Event::CutoutProgress { .. }
                        )
                })
                .cloned();
            if let Some(event) = over {
                return event;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("job {job} never ended");
    }

    #[test]
    fn a_songs_beats_are_told_by_its_job() {
        let (mut api, scratch, events) = api();
        let (path, _, song) = montage(&mut api, &scratch, 1, 5.0);
        let Reply::Started(started) = ok(api.dispatch(Request::BeatsFind {
            path: path.clone(),
            media_id: song.clone(),
        })) else {
            panic!("not a job");
        };
        match ended(&events, &started.job) {
            Event::BeatsDone {
                media_id,
                tempo,
                beats,
                bars,
                ..
            } => {
                assert_eq!((media_id, tempo), (song, Some(120.0)));
                assert_eq!(beats.len(), 20);
                assert_eq!(bars, [0, 4, 8, 12, 16]);
            }
            other => panic!("ended with {other:?}"),
        }
        err(api.dispatch(Request::BeatsFind {
            path,
            media_id: "nothing".to_owned(),
        }));
    }

    #[test]
    fn pictures_are_cut_at_the_songs_bars_in_one_step() {
        let (mut api, scratch, _events) = api();
        let (path, song, _) = montage(&mut api, &scratch, 1, 5.0);
        let cut = view(ok(api.dispatch(Request::BeatsCut {
            path: path.clone(),
            clip_id: song.clone(),
            marks: BeatMarks::Bar,
        })));
        assert!(cut.can_undo);
        let starts = |api: &Api| -> Vec<f64> {
            clips(api, &path)
                .iter()
                .filter(|(id, _)| id.to_string() != song)
                .map(|(_, item)| secs(item.start))
                .collect()
        };
        assert_eq!(starts(&api), [0.0, 2.0, 4.0]);
        ok(api.dispatch(Request::EditUndo { path: path.clone() }));
        assert_eq!(starts(&api), [0.0]);
    }

    #[test]
    fn a_montage_that_fits_ends_with_its_song() {
        let (mut api, scratch, _events) = api();
        // Two pictures of two seconds: the song outlasts them.
        let (path, song, _) = montage(&mut api, &scratch, 2, 2.0);
        view(ok(api.dispatch(Request::BeatsArrange {
            path: path.clone(),
            clip_id: song.clone(),
            marks: BeatMarks::Second,
            fit: true,
            at_least: None,
        })));
        let all = clips(&api, &path);
        let end = |wanted: bool| {
            all.iter()
                .filter(|(id, _)| (id.to_string() == song) == wanted)
                .map(|(_, item)| secs(item.start + item.len))
                .fold(0.0, f64::max)
        };
        assert!(end(false) < 9.0, "the pictures are over early");
        assert!(
            (end(true) - end(false)).abs() < 1e-6,
            "and the song with them"
        );
        let (_, sound) = all
            .iter()
            .find(|(id, _)| id.to_string() == song)
            .expect("the song");
        assert!(sound.sound.fade_out > TickDur::ZERO);
    }

    #[test]
    fn pictures_a_song_has_no_room_for_are_taken_off_or_left_after() {
        for fit in [true, false] {
            let (mut api, scratch, _events) = api();
            let (path, song, _) = montage(&mut api, &scratch, 30, 5.0);
            view(ok(api.dispatch(Request::BeatsArrange {
                path: path.clone(),
                clip_id: song.clone(),
                marks: BeatMarks::Every,
                fit,
                at_least: None,
            })));
            let last = clips(&api, &path)
                .iter()
                .map(|(_, item)| secs(item.start + item.len))
                .fold(0.0, f64::max);
            assert_eq!(last <= 10.0 + 1e-6, fit, "ends at {last}");
        }
    }

    #[test]
    fn beats_not_heard_yet_are_asked_for() {
        let (mut api, scratch, _events) = api();
        let (path, song, _) = montage(&mut api, &scratch, 1, 5.0);
        std::fs::remove_dir_all(Path::new(&path).join("cache")).expect("the cache");
        let refused = err(api.dispatch(Request::BeatsCut {
            path,
            clip_id: song,
            marks: BeatMarks::Bar,
        }));
        assert!(refused.message.contains("beats.find"), "{refused}");
    }

    #[test]
    fn a_timeline_with_no_cutout_needs_no_masks() {
        let (mut api, scratch, events) = api();
        let (path, _, _) = montage(&mut api, &scratch, 1, 5.0);
        let Reply::Started(started) = ok(api.dispatch(Request::CutoutFind { path })) else {
            panic!("not a job");
        };
        assert!(matches!(
            ended(&events, &started.job),
            Event::CutoutDone { .. }
        ));
        err(api.dispatch(Request::CutoutCancel {
            job: "another".to_owned(),
        }));
    }
}
