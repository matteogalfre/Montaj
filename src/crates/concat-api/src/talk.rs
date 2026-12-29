// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

//! Somebody talking, made tight: what the window's transcript page does by
//! hand, as three requests a shell can make one after the other. The voice
//! is heard once, as a job; the cut and the captions then read what was
//! heard.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use concat_core::Halt;
use concat_doc::TickDur;
use concat_doc::commands::Cue;
use concat_doc::model::{MediaId, Model};
use concat_footage::edits::{self, Cuts, plan, window};
use concat_footage::fillers::{self, Kind};
use concat_footage::pauses::Pauses;
use concat_footage::sound::Sound;
use concat_footage::transcript::{self, Facts, Known, Source};
use concat_footage::words::{Listener, Said};
use concat_host::captions::{Heard, HeardWord, heard_cues, place_captions};
use concat_speech::JobStage;
use concat_speech::transcribe::{TranscribeRequest, english_only, hearing};
use concat_speech::words::Word;

use super::{Api, caption_layout_change, caption_look, halt_error};
use crate::message::{ApiError, CaptionLayoutChange, EditorView, ErrorCode, Event, Started};

/// Hearing where somebody speaks is this much of the work, next to hearing
/// what they say.
const SPEAKING: f32 = 0.2;
/// Captions this close together follow on: the screen does not blink empty
/// over a cut.
const FOLLOWS: f64 = 0.6;
/// How wide a letter is for its height, in a heavy face and capitals, in the
/// word being said.
const LETTER: f64 = 0.78;
/// The smallest captions get to keep a long word in the frame.
const SMALLEST: f64 = 0.036;

/// The running listening: its job and what stops it.
#[derive(Default)]
pub(crate) struct TalkJob(Option<(String, Arc<AtomicBool>)>);

/// What hears the words, as a request names it.
#[derive(Clone, Copy)]
pub(crate) struct Ear<'a> {
    pub model: Option<&'a str>,
    pub language: Option<&'a str>,
}

/// How captions are asked for.
pub(crate) struct TalkCaptions<'a> {
    pub style: Option<&'a str>,
    pub size: Option<&'a str>,
    pub offset_y: Option<f64>,
    pub layout: Option<CaptionLayoutChange>,
}

/// The files heard on the timeline showing, each with where it is and the
/// stretches of it that play.
fn files(document: &Model) -> BTreeMap<Source, (String, Vec<(f64, f64)>)> {
    let mut out: BTreeMap<Source, (String, Vec<(f64, f64)>)> = BTreeMap::new();
    let Some(sequence) = document.view.showing else {
        return out;
    };
    for (clip, source) in transcript::clips(document, sequence) {
        let (Some(file), Some(shown)) = (
            document.media.get(source.0),
            document.items.get(clip).and_then(|item| window(item)),
        ) else {
            continue;
        };
        out.entry(source)
            .or_insert_with(|| (file.path.clone(), Vec::new()))
            .1
            .push(shown);
    }
    out
}

impl Api {
    /// [`crate::Request::TalkHear`].
    pub(crate) fn hear_talk(
        &mut self,
        path: &str,
        model: Option<String>,
        language: Option<String>,
    ) -> Result<Started, ApiError> {
        let (files, project) = {
            let session = self.session(path)?;
            (files(&session.document()), session.path().to_owned())
        };
        let started = Started {
            job: self.jobs.mint(),
            path: project.clone(),
            output: String::new(),
        };
        let stop = Arc::new(AtomicBool::new(false));
        self.talk = TalkJob(Some((started.job.clone(), Arc::clone(&stop))));
        let job = started.job.clone();
        let events = Arc::clone(&self.events);
        let transcriber = Arc::clone(&self.transcriber);
        let dirs = self.dirs.clone();
        self.background(
            started,
            "listening",
            move || {
                // The recogniser keeps its own hold of it while it hears.
                let say: Arc<dyn Fn(f32) + Send + Sync> = {
                    let (job, path) = (job.clone(), project.clone());
                    let last = Mutex::new(-1.0f32);
                    Arc::new(move |fraction: f32| {
                        let mut last = last.lock().unwrap_or_else(|held| held.into_inner());
                        if fraction - *last >= 0.01 {
                            *last = fraction;
                            events(Event::TalkProgress {
                                job: job.clone(),
                                path: path.clone(),
                                fraction: fraction.clamp(0.0, 1.0),
                            });
                        }
                    })
                };
                let speaking = if model.is_some() { SPEAKING } else { 1.0 };
                let count = files.len().max(1) as f32;
                let mut spoken: BTreeSet<MediaId> = BTreeSet::new();
                let mut words = 0;
                let mut work = || -> Result<(), Halt> {
                    for (index, (source, (file, windows))) in files.iter().enumerate() {
                        let base = index as f32 / count;
                        let sound =
                            Sound::of(&dirs, Path::new(file), source.1, &stop, &mut |part| {
                                say(base + part * speaking / count);
                            })?;
                        if sound.speech_level().is_none() {
                            continue;
                        }
                        spoken.insert(source.0);
                        let Some(model) = model.as_deref() else {
                            continue;
                        };
                        let whole = Said::default().left(windows, &sound).max(0.1);
                        let (heard_by, exact) = hearing(&dirs, model, language.as_deref());
                        let mut before = 0.0;
                        let mut listen = |from: f64, long: f64| {
                            let request = TranscribeRequest {
                                path: file.clone(),
                                audio_stream: source.1,
                                source_start: from,
                                window: long,
                                model_id: model.to_owned(),
                                language: (!english_only(model))
                                    .then(|| language.clone())
                                    .flatten(),
                                speech: Some(
                                    sound
                                        .speech
                                        .iter()
                                        .map(|s| {
                                            (s.0.max(from) - from, s.1.min(from + long) - from)
                                        })
                                        .filter(|(start, end)| start < end)
                                        .collect(),
                                ),
                            };
                            let (say, stop) = (Arc::clone(&say), Arc::clone(&stop));
                            let hears = Arc::clone(&transcriber);
                            let sofar = before;
                            let heard = transcriber.transcribe(&dirs, &request, move |stage| {
                                if stop.load(Ordering::Relaxed) {
                                    hears.cancel();
                                }
                                if let JobStage::Working { done, .. } = stage {
                                    let part = (sofar + long * f64::from(done)) / whole;
                                    let of = speaking + (1.0 - speaking) * part.min(1.0) as f32;
                                    say(base + of / count);
                                }
                            });
                            before += long;
                            heard
                        };
                        let mut listener = Listener {
                            model: &heard_by,
                            language: language.as_deref(),
                            exact,
                            listen: &mut listen,
                        };
                        let said = Said::of(
                            &dirs,
                            Path::new(file),
                            source.1,
                            &sound,
                            windows,
                            &mut listener,
                            &stop,
                        )?;
                        words += said.words.len();
                    }
                    Ok(())
                };
                match work() {
                    Ok(()) => Event::TalkDone {
                        job,
                        path: project,
                        spoken: spoken.iter().map(ToString::to_string).collect(),
                        words,
                    },
                    Err(halt) => Event::TalkFailed {
                        job,
                        path: project,
                        error: halt_error(halt, "The listening was cancelled"),
                    },
                }
            },
            |job, path, error| Event::TalkFailed { job, path, error },
        )
    }

    /// [`crate::Request::TalkCancel`].
    pub(crate) fn cancel_talk(&mut self, job: &str) -> Result<(), ApiError> {
        self.jobs.reap(&self.book);
        let running = self.jobs.running.iter().any(|(name, _)| name == job);
        match &self.talk.0 {
            Some((name, stop)) if running && name == job => {
                stop.store(true, Ordering::Relaxed);
                self.transcriber.cancel();
                Ok(())
            }
            _ => Err(ApiError::new(
                ErrorCode::NotFound,
                format!("no job {job} is running"),
            )),
        }
    }

    /// What [`Api::hear_talk`] found, read back.
    fn heard_talk(&self, document: &Model, ear: Ear<'_>) -> Facts {
        let by = ear
            .model
            .map(|model| hearing(&self.dirs, model, ear.language).0);
        files(document)
            .into_iter()
            .filter_map(|(source, (file, _))| {
                let file = Path::new(&file);
                let sound = Sound::known(&self.dirs, file, source.1)?;
                let said = by
                    .as_deref()
                    .and_then(|model| Said::known(&self.dirs, file, source.1, model, ear.language));
                let fillers = said
                    .as_ref()
                    .map(|said| fillers::find(said, &sound, ear.language))
                    .unwrap_or_default();
                Some((
                    source,
                    Known {
                        sound: Arc::new(sound),
                        said: said.map(Arc::new),
                        fillers: fillers.into(),
                    },
                ))
            })
            .collect()
    }

    /// [`crate::Request::TalkTighten`].
    pub(crate) fn tighten_talk(
        &mut self,
        path: &str,
        ear: Ear<'_>,
        settings: Pauses,
    ) -> Result<EditorView, ApiError> {
        let sane = |seconds: f64| seconds.is_finite() && (0.0..=10.0).contains(&seconds);
        if !sane(settings.shortest) || !sane(settings.keep) {
            return Err(ApiError::invalid("a pause is from 0 to 10 seconds"));
        }
        let document = self.session(path)?.document();
        let facts = self.heard_talk(&document, ear);
        if facts.is_empty() {
            return Err(ApiError::invalid("nothing is heard yet: talk.hear"));
        }
        let Some(command) = plan(&document, &tight(&document, &facts, &settings)).command() else {
            return Ok(super::view_of(self.session(path)?, None));
        };
        self.apply_doc(path, command)
    }

    /// [`crate::Request::TalkCaptions`].
    pub(crate) fn caption_talk(
        &mut self,
        path: &str,
        ear: Ear<'_>,
        asked: TalkCaptions<'_>,
    ) -> Result<EditorView, ApiError> {
        let (bottom, font_size) = caption_look(None, asked.size)?;
        let offset = asked.offset_y.unwrap_or(bottom);
        if !(-0.5..=0.5).contains(&offset) {
            return Err(ApiError::invalid("offsetY is from -0.5 to 0.5"));
        }
        let style = match asked.style {
            None => concat_host::caption_styles::classic().clone(),
            Some(id) => concat_host::caption_styles::find(&self.dirs, id).ok_or_else(|| {
                ApiError::invalid(format!(
                    "unknown caption style {id:?}: captions.styles lists them"
                ))
            })?,
        };
        let split = style.layout.with(caption_layout_change(asked.layout)?);
        let base = style.title(font_size);
        let document = self.session(path)?.document();
        let facts = self.heard_talk(&document, ear);
        let mut cues = Vec::new();
        for (id, source) in document
            .view
            .showing
            .map(|sequence| transcript::clips(&document, sequence))
            .unwrap_or_default()
        {
            let (Some(item), Some(said)) = (
                document.items.get(id),
                facts.get(&source).and_then(|known| known.said.as_ref()),
            ) else {
                continue;
            };
            let Some((from, to)) = window(item) else {
                continue;
            };
            let long = edits::seconds(TickDur::from(item.len));
            let speed = if long > 0.0 { (to - from) / long } else { 1.0 };
            let words = spoken_in(&said.words, from, to);
            let heard: Vec<Heard> = concat_speech::words::captions(&words, split)
                .into_iter()
                .map(|line| Heard {
                    start: line.start,
                    end: line.end,
                    text: line.text,
                    words: line
                        .words
                        .into_iter()
                        .map(|word| HeardWord {
                            start: word.start,
                            end: word.end,
                            text: word.text,
                            keyword: word.keyword,
                        })
                        .collect(),
                })
                .collect();
            cues.extend(heard_cues(
                &heard,
                Some(id),
                item.start.display_seconds(),
                speed,
            ));
        }
        follow_on(&mut cues);
        let frame = document
            .view
            .showing
            .and_then(|sequence| document.sequences.get(sequence))
            .map_or(1.0, |sequence| {
                f64::from(sequence.frame.width.get()) / f64::from(sequence.frame.height.get())
            });
        let look = (offset, fitted(font_size * style.size, &cues, frame));
        let Some(command) = place_captions(cues, look, Some(&base)) else {
            return Err(ApiError::invalid("there are no words to place"));
        };
        self.apply_doc(path, command)
    }
}

/// What goes from each clip somebody speaks in: its pauses, and what was
/// said and not meant where the words are timed well enough to cut by.
fn tight(document: &Model, facts: &Facts, settings: &Pauses) -> Vec<Cuts> {
    let Some(sequence) = document.view.showing else {
        return Vec::new();
    };
    transcript::clips(document, sequence)
        .into_iter()
        .filter_map(|(clip, source)| {
            let known = facts.get(&source)?;
            known.sound.speech_level()?;
            let (from, to) = window(document.items.get(clip)?)?;
            let mut cuts = settings.find(&known.sound, from, to);
            if known.said.as_ref().is_some_and(|said| said.exact) {
                // A habit is a meaning too: "you know" stays.
                cuts.extend(
                    known
                        .fillers
                        .iter()
                        .filter(|filler| filler.kind != Kind::Phrase)
                        .map(|filler| filler.cut),
                );
            }
            Some(Cuts { clip, source: cuts })
        })
        .collect()
}

/// The words said between `from` and `to` of a file, timed from `from`: a
/// word belongs where most of it is.
fn spoken_in(words: &[Word], from: f64, to: f64) -> Vec<Word> {
    words
        .iter()
        .filter(|word| (from..to).contains(&((word.start + word.end) / 2.0)))
        .map(|word| Word {
            start: word.start.max(from) - from,
            end: word.end.min(to) - from,
            ..word.clone()
        })
        .collect()
}

/// The size captions are drawn at so that no word of theirs leaves the
/// frame: letters are about this wide for their height in a heavy face, and
/// a word swells as it is said. Never so small it cannot be read.
fn fitted(size: f64, cues: &[Cue], shape: f64) -> f64 {
    let longest = cues
        .iter()
        .flat_map(|cue| cue.words.split_whitespace())
        .map(|word| word.chars().count())
        .max()
        .unwrap_or(1);
    let widest = 0.88 * shape / (longest as f64 * LETTER);
    size.min(widest.max(SMALLEST))
}

/// Each caption kept up until the next when that comes soon, and none over
/// the next.
fn follow_on(cues: &mut [Cue]) {
    for at in 1..cues.len() {
        let next = cues[at].start;
        let cue = &mut cues[at - 1];
        let gap = edits::seconds(next - (cue.start + cue.len));
        if gap < FOLLOWS
            && let Some(len) = (next - cue.start).to_len()
        {
            cue.len = len;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Request;
    use crate::tests::{api, clips, err, ok, project};
    use concat_doc::model::Content;
    use concat_footage::store::{Key, Store};
    use concat_speech::transcribe::Segment;
    use serde_json::json;

    fn word(start: f64, end: f64, text: &str) -> Word {
        Word {
            start,
            end,
            text: text.to_owned(),
            confidence: 1.0,
            keyword: false,
        }
    }

    fn ask(value: serde_json::Value) -> Request {
        serde_json::from_value(value).expect("parses")
    }

    /// A project with ten seconds of somebody talking on it: two lines, two
    /// seconds of nothing between them, an "um" in the second.
    fn talking(api: &mut Api, scratch: &tempfile::TempDir, exact: bool) -> String {
        let path = project(api, scratch, "talk");
        let file = scratch.path().join("talk.wav");
        let rate = 8000u32;
        let size = rate * 10 * 2;
        let mut out = b"RIFF".to_vec();
        out.extend((36 + size).to_le_bytes());
        out.extend(b"WAVEfmt ");
        out.extend(16u32.to_le_bytes());
        out.extend([1, 0, 1, 0]);
        out.extend(rate.to_le_bytes());
        out.extend((rate * 2).to_le_bytes());
        out.extend([2, 0, 16, 0]);
        out.extend(b"data");
        out.extend(size.to_le_bytes());
        out.resize(out.len() + size as usize, 0);
        std::fs::write(&file, out).expect("written");
        let name = file.to_string_lossy().into_owned();
        api.import(&path, &name).expect("it reads");
        let document = api.open_session(&path).expect("open").document();
        let id = document.media.iter().next().expect("in the bin").0;
        ok(api.dispatch(ask(json!({
            "method": "edit.apply", "path": path,
            "command": { "op": "addClipsInSequence", "mediaIds": [id.to_string()], "start": 0.0, "trackId": null, "ripple": false }
        }))));
        let mut sound = Sound {
            seconds: 10.0,
            levels: vec![concat_footage::sound::SILENT; 10 * concat_footage::sound::LEVELS],
            speech: vec![(0.0, 3.0), (5.0, 10.0)],
        };
        for (from, to) in sound.speech.clone() {
            let at = |s: f64| (s * concat_footage::sound::LEVELS as f64) as usize;
            sound.levels[at(from)..at(to)].fill(-20);
        }
        let key = Key::of(&file).expect("a key");
        Store::open(&api.dirs).put(&key, "0", &sound);
        let words = [
            word(0.0, 1.0, "Bonjour"),
            word(1.0, 3.0, "Maurice."),
            word(5.0, 6.0, "On"),
            word(6.4, 7.0, "euh"),
            word(7.4, 10.0, "plonge."),
        ];
        let mut listen = |from: f64, long: f64| {
            let words: Vec<Word> = words
                .iter()
                .filter(|w| w.start >= from && w.start < from + long)
                .map(|w| word(w.start - from, w.end - from, &w.text))
                .collect();
            Ok(vec![Segment {
                start: 0.0,
                end: long,
                text: String::new(),
                words,
            }])
        };
        let mut listener = Listener {
            model: "test",
            language: None,
            exact,
            listen: &mut listen,
        };
        let never = AtomicBool::new(false);
        Said::of(
            &api.dirs,
            &file,
            None,
            &sound,
            &[(0.0, 10.0)],
            &mut listener,
            &never,
        )
        .expect("heard");
        path
    }

    fn tighten(path: &str) -> Request {
        ask(
            json!({ "method": "talk.tighten", "path": path, "model": "test", "shortest": 0.35, "keep": 0.1 }),
        )
    }

    fn long(api: &mut Api, path: &str) -> f64 {
        clips(api, path)
            .iter()
            .filter(|(_, item)| matches!(item.content, Content::Media(_)))
            .map(|(_, item)| edits::seconds(TickDur::from(item.len)))
            .sum()
    }

    #[test]
    fn a_pause_goes_and_a_breath_of_it_stays() {
        let (mut api, scratch, _) = api();
        let path = talking(&mut api, &scratch, false);
        ok(api.dispatch(tighten(&path)));
        let left = long(&mut api, &path);
        assert!((left - 8.2).abs() < 0.1, "{left}");
        // Rough times cut no word: the "euh" is still there.
        ok(api.dispatch(ask(json!({ "method": "edit.undo", "path": path }))));
        assert!((long(&mut api, &path) - 10.0).abs() < 0.05, "one step back");
    }

    #[test]
    fn an_um_goes_where_words_are_timed_well() {
        let (mut api, scratch, _) = api();
        let path = talking(&mut api, &scratch, true);
        ok(api.dispatch(tighten(&path)));
        let left = long(&mut api, &path);
        assert!(left < 7.8, "{left}");
    }

    #[test]
    fn captions_follow_the_cut_and_never_overlap() {
        let (mut api, scratch, _) = api();
        let path = talking(&mut api, &scratch, true);
        ok(api.dispatch(tighten(&path)));
        ok(api.dispatch(ask(json!({
            "method": "talk.captions", "path": path, "model": "test",
            "style": "concat.punch", "offsetY": 0.17
        }))));
        let rows = api.list_captions(&path, None).expect("a list");
        let said: String = rows
            .iter()
            .map(|row| row.text.to_lowercase() + " ")
            .collect();
        assert!(
            said.contains("bonjour") && said.contains("plonge"),
            "{said}"
        );
        assert!(!said.contains("euh"), "{said}");
        for pair in rows.windows(2) {
            assert!(
                pair[0].end <= pair[1].start + 0.001,
                "{} {}",
                pair[0].end,
                pair[1].start
            );
        }
        let end = long(&mut api, &path);
        assert!(rows.last().expect("one").end <= end + 0.1);
    }

    #[test]
    fn nothing_heard_yet_is_refused() {
        let (mut api, scratch, _) = api();
        let path = project(&mut api, &scratch, "quiet");
        err(api.dispatch(tighten(&path)));
        err(api.dispatch(ask(json!({ "method": "talk.captions", "path": path }))));
        err(api.dispatch(ask(json!({ "method": "talk.cancel", "job": "none" }))));
    }

    #[test]
    fn a_long_word_stays_in_the_frame() {
        let cue = |words: &str| Cue {
            start: concat_doc::Tick::ZERO,
            len: concat_doc::TickLen::ONE,
            words: words.to_owned(),
            times: Vec::new(),
            heard: None,
        };
        let upright = 9.0 / 16.0;
        assert_eq!(fitted(0.06, &[cue("on y va")], upright), 0.06);
        let long = fitted(0.06, &[cue("on y va"), cue("magnifiquement")], upright);
        assert!(long < 0.06 && 14.0 * LETTER * long < upright, "{long}");
        assert_eq!(fitted(0.06, &[cue(&"a".repeat(80))], upright), SMALLEST);
    }
}
