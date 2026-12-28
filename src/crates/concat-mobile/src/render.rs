// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

//! The thread that owns the preview Surface and the GPU device behind it.
//!
//! The host's rule is that a monitor frame is decoded anywhere and drawn
//! only on the thread that owns the device (`Monitor::texture_of`). With no
//! Slint renderer here, this thread is that owner: it makes the wgpu device
//! on the Surface's ANativeWindow, hands it to a `Monitor::with_gpu_watching`, and
//! draws each frame's texture straight onto the Surface - no readback, which
//! the Slint phone build cannot avoid today (its monitor composites on the
//! CPU, platform.rs). The CPU path (`Monitor::frame` into a locked
//! ANativeWindow buffer) is kept beside it for comparison.
//!
//! Paused, it sleeps until a seek arrives and draws only the newest one.
//! Playing, it draws at the timeline's rate from the audio clock, skipping a
//! frame it is late for rather than queueing it.
// Off Android there is no Surface, so the drawing half is never reached.
#![cfg_attr(not(target_os = "android"), allow(dead_code))]

use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use concat_doc::model::Frame;
use concat_export::ExportClip;
use concat_host::playback::Playback;

use crate::Stats;

enum Msg {
    Attach {
        window: u64,
        width: u32,
        height: u32,
        mode: String,
        reply: mpsc::Sender<Result<String, String>>,
    },
    Detach {
        reply: mpsc::Sender<()>,
    },
    Seek {
        at: f64,
        sent: Instant,
    },
    Edit {
        clips: Arc<Vec<ExportClip>>,
        frame: Frame,
    },
    Playing {
        on: bool,
        duration: f64,
    },
    Easy(bool),
    ResetStats,
}

/// The edit as the monitor draws it.
struct Doc {
    clips: Arc<Vec<ExportClip>>,
    /// The frame of the sequence showing.
    frame: Frame,
    /// Playing at half the size; see [`Handle::easy`].
    easy: bool,
    /// The part of its size it plays at; see [`Relief`].
    part: f64,
}

impl Doc {
    /// The frame's size in pixels.
    fn size(&self) -> (u32, u32) {
        (self.frame.width.get(), self.frame.height.get())
    }

    /// The size it is drawn at on `surface`: half of what fits while a hot
    /// phone plays it.
    fn size_on(&self, surface: (u32, u32), moving: bool) -> (u32, u32) {
        let whole = fit(self.size(), surface);
        let part = match (moving, self.easy) {
            (false, _) => return whole,
            (true, true) => self.part.min(0.5),
            (true, false) => self.part,
        };
        if part >= 1.0 {
            return whole;
        }
        let less = |side: u32| (f64::from(side) * part).round() as u32;
        fit(self.size(), (less(whole.0), less(whole.1)))
    }
}

/// The render thread, as the engine holds it.
pub struct Handle {
    tx: Mutex<mpsc::Sender<Msg>>,
    stats: Arc<Mutex<Stats>>,
}

impl Handle {
    /// Starts the thread.
    pub fn start(playback: Arc<Playback>) -> Handle {
        let (tx, rx) = mpsc::channel();
        let stats = Arc::new(Mutex::new(Stats::default()));
        let shared = Arc::clone(&stats);
        std::thread::Builder::new()
            .name("spike-render".into())
            .spawn(move || run(rx, playback, shared))
            .expect("could not start the render thread");
        Handle {
            tx: Mutex::new(tx),
            stats,
        }
    }

    fn send(&self, msg: Msg) {
        let _ = self
            .tx
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .send(msg);
    }

    /// Draws on `window` from now on; see `Engine::attach_surface`.
    pub fn attach(
        &self,
        window: u64,
        width: u32,
        height: u32,
        mode: &str,
    ) -> Result<String, String> {
        let (reply, answer) = mpsc::channel();
        self.send(Msg::Attach {
            window,
            width,
            height,
            mode: mode.to_owned(),
            reply,
        });
        answer
            .recv()
            .unwrap_or_else(|_| Err("the render thread is gone".to_owned()))
    }

    /// Stops drawing on the window, and returns once it has.
    pub fn detach(&self) {
        let (reply, answer) = mpsc::channel();
        self.send(Msg::Detach { reply });
        let _ = answer.recv();
    }

    /// Shows the frame at `at`.
    pub fn seek(&self, at: f64) {
        self.send(Msg::Seek {
            at,
            sent: Instant::now(),
        });
    }

    /// A new edit to draw.
    pub fn edit(&self, clips: Arc<Vec<ExportClip>>, frame: Frame) {
        self.send(Msg::Edit { clips, frame });
    }

    /// Playback started or stopped.
    pub fn playing(&self, on: bool, duration: f64) {
        self.send(Msg::Playing { on, duration });
    }

    /// Plays at half the size, or whole again: what a hot phone is given.
    pub fn easy(&self, on: bool) {
        self.send(Msg::Easy(on));
    }

    /// The numbers so far.
    pub fn stats(&self) -> Stats {
        self.stats
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Starts the numbers again.
    pub fn reset_stats(&self) {
        self.send(Msg::ResetStats);
    }
}

fn ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

/// The frame size for a surface: the timeline's frame fitted inside it,
/// never larger than the frame itself, even in both directions.
pub(crate) fn fit(video: (u32, u32), surface: (u32, u32)) -> (u32, u32) {
    let (vw, vh) = (video.0.max(2) as f64, video.1.max(2) as f64);
    let (sw, sh) = (surface.0.max(2) as f64, surface.1.max(2) as f64);
    let scale = (sw / vw).min(sh / vh).min(1.0);
    let even = |value: f64| ((value.round() as u32) & !1).max(2);
    (even(vw * scale), even(vh * scale))
}

fn run(rx: mpsc::Receiver<Msg>, playback: Arc<Playback>, stats: Arc<Mutex<Stats>>) {
    let mut target: Option<target::Target> = None;
    let mut doc: Option<Doc> = None;
    let mut playing = false;
    let mut easy = false;
    let mut duration = 0.0f64;
    // The instant to draw, since when it is wanted, and whether a picture
    // near it will do: a finger on the timeline.
    let mut pending: Option<(f64, Instant, bool)> = None;
    // Where a picture near the playhead stands for the one there.
    let mut settle: Option<f64> = None;
    let mut relief = Relief::default();
    let mut next_frame = Instant::now();
    let mut window_start = Instant::now();
    let mut window_frames = 0u32;
    let mut scrub_total = 0.0f64;
    let mut run = Run::default();
    let mut drag = Drag::default();
    let filler = Filler::start();
    let mut last_at = 0.0f64;
    let stat = |with: &dyn Fn(&mut Stats)| {
        with(
            &mut stats
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        );
    };

    loop {
        let message = if playing && target.is_some() {
            let wait = next_frame.saturating_duration_since(Instant::now());
            match rx.recv_timeout(wait) {
                Ok(message) => Some(message),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
        } else if let Some(at) = settle {
            match rx.recv_timeout(SETTLE) {
                Ok(message) => Some(message),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    settle = None;
                    pending = Some((at, Instant::now(), false));
                    None
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
        } else if drag.shown > 0 {
            // A finger that has stopped: what the drag was like is said.
            match rx.recv_timeout(DRAG_OVER) {
                Ok(message) => Some(message),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    std::mem::take(&mut drag).say();
                    None
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
        } else {
            match rx.recv() {
                Ok(message) => Some(message),
                Err(_) => return,
            }
        };
        let mut messages: Vec<Msg> = message.into_iter().collect();
        messages.extend(rx.try_iter());
        for message in messages {
            match message {
                Msg::Attach {
                    window,
                    width,
                    height,
                    mode,
                    reply,
                } => {
                    // A new window replaces the old: drop the old surface
                    // first, the device stays.
                    if let Some(old) = target.take() {
                        old.release_surface();
                    }
                    let made = target::Target::attach(window, width, height, &mode);
                    let answer = made
                        .as_ref()
                        .map(|made| made.describe())
                        .map_err(Clone::clone);
                    if let Ok(made) = made {
                        stat(&|stats| {
                            *stats = Stats {
                                renderer: made.describe(),
                                ..Stats::default()
                            }
                        });
                        scrub_total = 0.0;
                        target = Some(made);
                    } else if let Err(error) = &answer {
                        log::error!("could not attach the surface: {error}");
                        stat(&|stats| stats.last_error = error.clone());
                    }
                    let _ = reply.send(answer);
                }
                Msg::Detach { reply } => {
                    if let Some(old) = target.take() {
                        old.release_surface();
                    }
                    let _ = reply.send(());
                }
                Msg::Seek { at, sent } => {
                    // The newest seek wins; the time it waited counts from
                    // the first one it superseded, as a finger feels it.
                    let since = pending.map_or(sent, |(_, first, _)| first);
                    pending = Some((at, since, true));
                    settle = None;
                }
                Msg::Edit { clips, frame } => {
                    // The clips may be the ones it had, and what was found for
                    // them new: the masks of a cutout lie in the project's
                    // folder, read once as the plan is made.
                    if let Some(target) = &target {
                        target.monitor().forget_plan();
                    }
                    duration = clips
                        .iter()
                        .map(|clip| clip.start + clip.duration)
                        .fold(0.0, f64::max);
                    doc = Some(Doc {
                        clips,
                        frame,
                        easy,
                        part: relief.part(),
                    });
                    if pending.is_none() {
                        pending = Some((playback.position_now(), Instant::now(), false));
                    }
                }
                Msg::Playing {
                    on,
                    duration: total,
                } => {
                    playing = on;
                    duration = total;
                    settle = None;
                    filler.stop();
                    if on {
                        next_frame = Instant::now();
                        window_start = Instant::now();
                        window_frames = 0;
                        stat(&|stats| stats.late_frames = 0);
                    } else if let Some(target) = target.as_ref() {
                        target.monitor().shrink();
                    }
                    std::mem::take(&mut run).say();
                }
                Msg::Easy(on) => {
                    easy = on;
                    if let Some(doc) = doc.as_mut() {
                        doc.easy = on;
                    }
                }
                Msg::ResetStats => {
                    scrub_total = 0.0;
                    stat(&|stats| {
                        *stats = Stats {
                            renderer: stats.renderer.clone(),
                            ..Stats::default()
                        }
                    });
                }
            }
        }

        // A device that is gone, or that refuses every frame, gives the
        // preview to the next rung down on the same window, and the frame
        // under the playhead is drawn again there.
        if let Some(described) = target::recover(&mut target) {
            stat(&|stats| {
                stats.renderer = described.clone();
                stats.fallbacks += 1;
            });
            if !playing && pending.is_none() {
                pending = Some((playback.position_now(), Instant::now(), false));
            }
        }
        let (Some(drawing), Some(doc)) = (target.as_mut(), doc.as_mut()) else {
            continue;
        };
        let fps = doc.frame.rate.display_per_second().max(1.0);
        let interval = Duration::from_secs_f64(1.0 / fps);

        if playing {
            let now = Instant::now();
            if now < next_frame {
                continue;
            }
            let at = playback.position_now();
            if at >= duration {
                playback.pause();
                playing = false;
                pending = Some((duration, Instant::now(), false));
                continue;
            }
            let rate = doc.frame.rate;
            let per_second = f64::from(rate.num()) / f64::from(rate.den().max(1));
            let at = on_a_frame(at, per_second);
            let drawn = drawing.draw(doc, at, Draw::Playing);
            drawing.prefetch(doc, at);
            if let Ok(shown) = &drawn
                && let Some(part) = relief.after(shown.draw, interval, Instant::now())
            {
                log::info!(
                    "drawn at {:.0}% of its size from here on: a frame took {:.0} ms to draw",
                    part * 100.0,
                    ms(shown.draw)
                );
                doc.part = part;
            }
            let (left, right) = playback.take_levels();
            let peak = f64::from(left.max(right));
            stat(&|stats| stats.audio_peak = stats.audio_peak.max(peak));
            window_frames += 1;
            let mut late = 0u64;
            next_frame += interval;
            let after = Instant::now();
            if next_frame < after {
                // Late: the frames missed are skipped, not queued.
                late = ((after - next_frame).as_secs_f64() / interval.as_secs_f64()).ceil() as u64;
                next_frame = after + interval;
            }
            run.add(&drawn, late);
            let elapsed = window_start.elapsed();
            let window_fps = (elapsed >= Duration::from_secs(1)).then(|| {
                let rate = window_frames as f64 / elapsed.as_secs_f64();
                window_start = Instant::now();
                window_frames = 0;
                rate
            });
            stat(&|stats| {
                stats.late_frames += late;
                if let Some(rate) = window_fps {
                    stats.play_fps = rate;
                }
                note(stats, &drawn);
            });
        } else if let Some((at, since, near)) = pending.take() {
            let drawn = drawing.draw(doc, at, if near { Draw::Near } else { Draw::Exact });
            let waited = ms(since.elapsed());
            // Forward, only when it outruns the reader: rolling there with
            // every picture exact is better while it lasts.
            let exact = drawn.as_ref().is_ok_and(|shown| shown.exact);
            if near && (at < last_at || (at > last_at && !exact)) {
                filler.follow(at > last_at, drawing.requests(doc, at));
            }
            last_at = at;
            if let Ok(shown) = &drawn {
                scrub_total += waited;
                drag.add(waited, near, shown.picture);
                settle = (!shown.exact).then_some(at);
            }
            let total = scrub_total;
            stat(&|stats| {
                if drawn.is_ok() {
                    stats.scrubs += 1;
                    stats.last_scrub_ms = waited;
                    stats.max_scrub_ms = stats.max_scrub_ms.max(waited);
                    stats.mean_scrub_ms = total / stats.scrubs as f64;
                }
                note(stats, &drawn);
            });
        }
    }
}

/// How long after the last picture a drag is over.
const DRAG_OVER: Duration = Duration::from_millis(400);

/// One drag along the timeline, said in the log as a [`Run`] is.
#[derive(Default)]
struct Drag {
    began: Option<Instant>,
    ended: Option<Instant>,
    shown: u32,
    /// How many of them were not the one before again.
    others: u32,
    last: usize,
    waited: f64,
    slowest: f64,
    /// What the exact picture took once the finger rested.
    rested: Option<f64>,
}

impl Drag {
    fn add(&mut self, waited: f64, near: bool, picture: usize) {
        if !near {
            if self.shown > 0 {
                self.rested = Some(waited);
            }
            return;
        }
        let now = Instant::now();
        self.began.get_or_insert(now);
        self.ended = Some(now);
        self.shown += 1;
        self.others += u32::from(self.last != picture);
        self.last = picture;
        self.waited += waited;
        self.slowest = self.slowest.max(waited);
    }

    fn say(self) {
        let (Some(began), Some(ended)) = (self.began, self.ended) else {
            return;
        };
        // A tap or an edit is one picture, and no drag.
        if self.shown < 3 {
            return;
        }
        let took = (ended - began).as_secs_f64().max(0.001);
        log::info!(
            "dragged {took:.1} s at {:.1} pictures a second, {:.1} of them new; one came {:.0} ms after the finger, \
             {:.0} ms at worst, the exact one {:.0} ms after it rested",
            f64::from(self.shown - 1) / took,
            f64::from(self.others.saturating_sub(1)) / took,
            self.waited / f64::from(self.shown),
            self.slowest,
            self.rested.unwrap_or(0.0),
        );
    }
}

/// `at` moved into the output frame it falls in, always to the same place.
/// The clock runs between frames, and near the edge of one the picture drawn
/// and the ones decoded ahead took the instant for different frames: one of
/// them was then nobody's, and the playhead sought back for it.
fn on_a_frame(at: f64, fps: f64) -> f64 {
    if fps <= 0.0 {
        return at;
    }
    ((at * fps + 1e-6).floor() + 0.25) / fps
}

/// One stretch of playback, said in the log when it ends: how smooth it was
/// is a phone's to tell, and the log is where it can be read afterwards.
#[derive(Default)]
struct Run {
    began: Option<Instant>,
    frames: u64,
    late: u64,
    decode: Duration,
    draw: Duration,
    slowest: Duration,
}

impl Run {
    fn add(&mut self, drawn: &Drawn, late: u64) {
        self.began.get_or_insert_with(Instant::now);
        self.late += late;
        if let Ok(Shown { decode, draw, .. }) = drawn {
            self.frames += 1;
            self.decode += *decode;
            self.draw += *draw;
            self.slowest = self.slowest.max(*decode + *draw);
        }
    }

    fn say(self) {
        let Some(began) = self.began.filter(|_| self.frames > 0) else {
            return;
        };
        let took = began.elapsed().as_secs_f64().max(0.001);
        let each = |total: Duration| ms(total) / self.frames as f64;
        log::info!(
            "played {took:.1} s at {:.1} frames a second, {} skipped; a frame waited {:.1} ms for \
             its pictures and took {:.1} ms to draw, {:.0} ms at worst",
            self.frames as f64 / took,
            self.late,
            each(self.decode),
            each(self.draw),
            ms(self.slowest),
        );
        for (way, count) in concat_host::scheduler().pool().readers_opened() {
            log::info!("readers so far: {count} on {way}");
        }
    }
}

/// What a frame is drawn for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Draw {
    /// Playback: at the size the phone keeps up with.
    Playing,
    /// A finger on the timeline: the nearest picture that is there at once.
    Near,
    /// A playhead at rest: the picture there, at its whole size.
    Exact,
}

/// One frame drawn: what its pictures and its drawing took, and whether
/// they are the ones at its instant.
pub(crate) struct Shown {
    decode: Duration,
    draw: Duration,
    exact: bool,
    /// Tells one set of pictures from another, for [`Drag`] to count.
    picture: usize,
}

/// Which way a finger goes and the pictures it was last over.
type Heading = (bool, Vec<concat_media::FrameRequest>);

/// The thread that draws the pictures a finger is dragged towards; see
/// `ReaderPool::fill_towards`.
struct Filler {
    /// Nothing when there is nothing to do.
    heading: Arc<(Mutex<Option<Heading>>, Condvar)>,
}

impl Filler {
    fn start() -> Filler {
        let heading = Arc::new((Mutex::new(None), Condvar::new()));
        let shared = Arc::clone(&heading);
        let named = std::thread::Builder::new().name("concat-filler".into());
        if let Err(error) = named.spawn(move || Self::run(&shared)) {
            log::warn!("nothing is drawn ahead of a finger: {error}");
        }
        Filler { heading }
    }

    fn follow(&self, forward: bool, requests: Vec<concat_media::FrameRequest>) {
        *lock(&self.heading.0) = Some((forward, requests));
        self.heading.1.notify_one();
    }

    fn stop(&self) {
        *lock(&self.heading.0) = None;
    }

    fn run(heading: &(Mutex<Option<Heading>>, Condvar)) {
        let pool = concat_host::scheduler().pool();
        loop {
            let taken = {
                let mut wanted = lock(&heading.0);
                loop {
                    if let Some(taken) = wanted.as_ref() {
                        break taken.clone();
                    }
                    wanted = heading
                        .1
                        .wait(wanted)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                }
            };
            let (forward, requests) = &taken;
            let mut drew = false;
            for request in requests {
                // Of use while the finger goes the same way and has not
                // passed them, nor gone off by more than a second.
                let second = concat_core::time::Rational::from_int(1);
                let goes_on = |from: concat_core::time::Rational, to| {
                    lock(&heading.0).as_ref().is_some_and(|(way, now)| {
                        way == forward
                            && now.iter().any(|now| {
                                now.path == request.path
                                    && if *forward {
                                        now.time < to && now.time + second >= request.time
                                    } else {
                                        now.time >= from && now.time <= request.time + second
                                    }
                            })
                    })
                };
                drew |= pool
                    .fill_towards(request, *forward, &goes_on)
                    .unwrap_or(false);
            }
            if !drew {
                // All there: until the finger moves again.
                let mut wanted = lock(&heading.0);
                if wanted.as_ref() == Some(&taken) {
                    *wanted = None;
                }
            }
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// What one draw took, or why it did not happen.
pub(crate) type Drawn = Result<Shown, String>;

/// How long a finger rests on a picture near the playhead before the one
/// there is drawn.
const SETTLE: Duration = Duration::from_millis(100);

/// How small playback is drawn for its drawing to keep up. Effects,
/// transitions and stacked pictures cost by the pixel, and a smaller frame
/// that moves is worth more on a phone than a sharp one that stutters. The
/// footage is read as before, so a change of size costs no frame.
#[derive(Default)]
struct Relief {
    level: usize,
    /// Slow frames of late: two up for one, one down for a quick one.
    strain: u32,
    /// Since when every frame would have been quick a size up as well.
    calm: Option<Instant>,
    /// How many times it went back up and had to come down again.
    relapses: u32,
    rose: Option<Instant>,
}

impl Relief {
    const PARTS: [f64; 4] = [1.0, 0.75, 0.5, 0.35];
    /// Slow frames, counted as `strain` counts them, before it goes down.
    const STRAINED: u32 = 6;

    fn part(&self) -> f64 {
        Self::PARTS[self.level]
    }

    /// Takes in what a frame took to draw, of the `interval` it had; the
    /// new part when that changes.
    fn after(&mut self, draw: Duration, interval: Duration, now: Instant) -> Option<f64> {
        let load = draw.as_secs_f64() / interval.as_secs_f64().max(1e-6);
        if load > 0.7 {
            self.strain += 2;
            self.calm = None;
        } else {
            self.strain = self.strain.saturating_sub(1);
        }
        if self.strain >= Self::STRAINED {
            self.strain = 0;
            if self.level + 1 == Self::PARTS.len() {
                return None;
            }
            if self
                .rose
                .take()
                .is_some_and(|rose| now - rose < Duration::from_secs(10))
            {
                self.relapses = (self.relapses + 1).min(5);
            }
            self.level += 1;
            return Some(self.part());
        }
        let up = self.level.checked_sub(1)?;
        let grown = (Self::PARTS[up] / self.part()).powi(2);
        if load * grown > 0.5 {
            self.calm = None;
            return None;
        }
        let calm = *self.calm.get_or_insert(now);
        // Longer each time it was wrong, or a hard passage would have it
        // going up and down all through.
        if now - calm < Duration::from_secs(2 << self.relapses) {
            return None;
        }
        self.calm = None;
        self.rose = Some(now);
        self.level = up;
        Some(self.part())
    }
}

fn note(stats: &mut Stats, drawn: &Drawn) {
    match drawn {
        Ok(Shown { decode, draw, .. }) => {
            stats.frames += 1;
            stats.last_decode_ms = ms(*decode);
            stats.last_draw_ms = ms(*draw);
        }
        Err(error) => {
            if stats.last_error != *error {
                log::warn!("frame: {error}");
            }
            stats.last_error = error.clone();
        }
    }
}

fn spec(doc: &Doc, at: f64, surface: (u32, u32), draw: Draw) -> concat_host::preview::FrameSpec {
    let moving = draw == Draw::Playing;
    let size = doc.size_on(surface, moving);
    let canvas = doc.frame.canvas;
    concat_host::preview::FrameSpec {
        time: at,
        width: size.0,
        height: size.1,
        moving,
        color_space: concat_export::ColorSpace::of(&doc.frame.color),
        canvas: [canvas.r, canvas.g, canvas.b, canvas.a],
        nearest: draw == Draw::Near,
        read_for: Some(doc.size_on(surface, false)),
    }
}

#[cfg(target_os = "android")]
pub(crate) use target::set_floor;

#[cfg(target_os = "android")]
mod target {
    use std::ptr::NonNull;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
    use std::time::Instant;

    use concat_host::preview::Monitor;
    use ndk::hardware_buffer_format::HardwareBufferFormat;
    use ndk::native_window::NativeWindow;

    use super::{Doc, Draw, Drawn, Shown, spec};

    /// The device, kept across surfaces: a phone backgrounded and brought
    /// back gets a new Surface, not a new GPU.
    struct Device {
        instance: wgpu::Instance,
        adapter: wgpu::Adapter,
        device: wgpu::Device,
        queue: wgpu::Queue,
        monitor: Monitor,
        backend: wgpu::Backends,
        /// Set when the driver says the device is gone; see [`GpuTarget::broken`].
        lost: Arc<AtomicBool>,
    }

    /// The lowest rung a lost device has sent this process to: 0 Vulkan,
    /// 1 OpenGL ES, 2 the CPU. A later attach - the screen back from the
    /// background, another project - starts there rather than handing the
    /// preview to a driver that already failed it.
    static FLOOR: AtomicU8 = AtomicU8::new(0);

    /// Starts this process at `rung` or lower: the GPU guard's answer
    /// (see gpu_guard.rs), for a phone whose driver crashed a run.
    pub fn set_floor(rung: u8) {
        FLOOR.fetch_max(rung, Ordering::Relaxed);
    }

    /// Draws that failed in a row before the device is given up on: a
    /// driver that refuses every frame without saying it is lost.
    const FAILURES: u32 = 3;

    /// Kept between attaches on this thread only.
    static KEPT: std::sync::Mutex<Option<KeptDevice>> = std::sync::Mutex::new(None);
    struct KeptDevice(Device);

    pub enum Target {
        Gpu(Box<GpuTarget>),
        Cpu(CpuTarget),
    }

    pub struct GpuTarget {
        gpu: Device,
        /// Draws that failed in a row; see [`FAILURES`].
        failures: u32,
        surface: wgpu::Surface<'static>,
        config: wgpu::SurfaceConfiguration,
        pipeline: wgpu::RenderPipeline,
        layout: wgpu::BindGroupLayout,
        sampler: wgpu::Sampler,
        described: String,
        // Last: the surface above must go before the window's reference.
        _window: NativeWindow,
    }

    pub struct CpuTarget {
        window: NativeWindow,
        monitor: Monitor,
        geometry: (u32, u32),
        size: (u32, u32),
    }

    const BLIT: &str = r#"
@group(0) @binding(0) var picture: texture_2d<f32>;
@group(0) @binding(1) var linear_sampler: sampler;
struct Out { @builtin(position) position: vec4<f32>, @location(0) uv: vec2<f32> };
@vertex fn vs(@builtin(vertex_index) index: u32) -> Out {
    var corners = array<vec2<f32>, 3>(vec2(-1.0, -1.0), vec2(3.0, -1.0), vec2(-1.0, 3.0));
    let at = corners[index];
    var out: Out;
    out.position = vec4(at, 0.0, 1.0);
    out.uv = vec2((at.x + 1.0) * 0.5, 1.0 - (at.y + 1.0) * 0.5);
    return out;
}
@fragment fn fs_plain(in: Out) -> @location(0) vec4<f32> {
    return textureSample(picture, linear_sampler, in.uv);
}
// An sRGB surface encodes on write; the picture is encoded already.
@fragment fn fs_linear(in: Out) -> @location(0) vec4<f32> {
    let c = textureSample(picture, linear_sampler, in.uv);
    return vec4(pow(c.rgb, vec3(2.2)), c.a);
}
"#;

    impl Target {
        pub fn attach(window: u64, width: u32, height: u32, mode: &str) -> Result<Target, String> {
            let pointer = NonNull::new(window as *mut ndk_sys::ANativeWindow)
                .ok_or_else(|| "no window".to_owned())?;
            // SAFETY: the Kotlin side hands over the reference
            // ANativeWindow_fromSurface acquired; this owns it now.
            let window = unsafe { NativeWindow::from_ptr(pointer) };
            let floor = FLOOR.load(Ordering::Relaxed);
            let rung = match mode {
                "cpu" => 2,
                "gl" => 1,
                _ => 0,
            }
            .max(floor);
            Ok(Target::from_rung(window, width, height, rung))
        }

        /// The preview on `window` at `rung` or, where that will not draw,
        /// the next one down; the CPU always draws.
        fn from_rung(window: NativeWindow, width: u32, height: u32, rung: u8) -> Target {
            for (at, backend) in [(0, wgpu::Backends::VULKAN), (1, wgpu::Backends::GL)] {
                if rung > at {
                    continue;
                }
                match GpuTarget::new(window.clone(), width, height, backend) {
                    Ok(target) => return Target::Gpu(Box::new(target)),
                    Err(error) => log::warn!("{backend:?} would not draw on the surface ({error})"),
                }
            }
            Target::cpu(window, width, height)
        }

        fn cpu(window: NativeWindow, width: u32, height: u32) -> Target {
            Target::Cpu(CpuTarget {
                window,
                monitor: Monitor::new().from_light_copies(),
                geometry: (0, 0),
                size: (width, height),
            })
        }

        /// Whether the device under the preview is gone or keeps failing,
        /// and the preview has to move to the next rung down.
        fn broken(&self) -> bool {
            match self {
                Target::Gpu(gpu) => gpu.broken(),
                Target::Cpu(_) => false,
            }
        }

        /// The preview one rung down on the same window, the device given
        /// up rather than kept for the next attach; later attaches in this
        /// process start at that rung too.
        fn fall_back(self) -> Target {
            let Target::Gpu(gpu) = self else {
                return self;
            };
            let rung = if gpu.gpu.backend == wgpu::Backends::VULKAN {
                1
            } else {
                2
            };
            FLOOR.fetch_max(rung, Ordering::Relaxed);
            let (width, height) = (gpu.config.width, gpu.config.height);
            let window = gpu._window.clone();
            drop(gpu);
            let next = Target::from_rung(window, width, height, rung);
            log::warn!(
                "the preview's {} device was lost; it draws on {} now",
                if rung == 1 { "Vulkan" } else { "OpenGL ES" },
                next.describe()
            );
            next
        }

        pub fn describe(&self) -> String {
            match self {
                Target::Gpu(gpu) => gpu.described.clone(),
                Target::Cpu(_) => "cpu: Monitor::frame into ANativeWindow_lock".to_owned(),
            }
        }

        pub fn monitor(&self) -> &Monitor {
            match self {
                Target::Gpu(gpu) => &gpu.gpu.monitor,
                Target::Cpu(cpu) => &cpu.monitor,
            }
        }

        /// Gives the surface up, keeping the device for the next one.
        pub fn release_surface(self) -> Option<()> {
            if let Target::Gpu(gpu) = self {
                let GpuTarget { gpu, surface, .. } = *gpu;
                drop(surface);
                *KEPT.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) =
                    Some(KeptDevice(gpu));
            }
            Some(())
        }

        pub fn prefetch(&self, doc: &Doc, at: f64) {
            let surface = match self {
                Target::Gpu(gpu) => (gpu.config.width, gpu.config.height),
                Target::Cpu(cpu) => cpu.size,
            };
            self.monitor().prefetch(
                Arc::clone(&doc.clips),
                &doc.frame,
                spec(doc, at, surface, Draw::Playing),
                8,
            );
        }

        /// What the frame at `at` reads, as a scrub draws it.
        pub fn requests(&self, doc: &Doc, at: f64) -> Vec<concat_media::FrameRequest> {
            let surface = match self {
                Target::Gpu(gpu) => (gpu.config.width, gpu.config.height),
                Target::Cpu(cpu) => cpu.size,
            };
            self.monitor().requests_at(
                Arc::clone(&doc.clips),
                &doc.frame,
                spec(doc, at, surface, Draw::Near),
            )
        }

        pub fn draw(&mut self, doc: &Doc, at: f64, draw: Draw) -> Drawn {
            match self {
                Target::Gpu(gpu) => gpu.draw(doc, at, draw),
                Target::Cpu(cpu) => cpu.draw(doc, at, draw),
            }
        }
    }

    /// When the preview's device is gone or keeps failing, moves it a
    /// rung down on the same window; the new renderer, said, when it did.
    pub fn recover(slot: &mut Option<Target>) -> Option<String> {
        if !slot.as_ref().is_some_and(Target::broken) {
            return None;
        }
        let next = slot.take()?.fall_back();
        let described = next.describe();
        *slot = Some(next);
        Some(described)
    }

    impl GpuTarget {
        fn new(
            window: NativeWindow,
            width: u32,
            height: u32,
            backend: wgpu::Backends,
        ) -> Result<GpuTarget, String> {
            use raw_window_handle::{
                AndroidDisplayHandle, AndroidNdkWindowHandle, RawDisplayHandle, RawWindowHandle,
            };
            let kept = KEPT
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take()
                .map(|kept| kept.0)
                .filter(|kept| kept.backend == backend);
            let instance = match &kept {
                Some(kept) => kept.instance.clone(),
                None => wgpu::Instance::new(wgpu::InstanceDescriptor {
                    backends: backend,
                    ..wgpu::InstanceDescriptor::new_without_display_handle()
                }),
            };
            // SAFETY: the window outlives the surface - both live in the
            // target, the surface dropped first.
            let surface = unsafe {
                instance.create_surface_unsafe(wgpu::SurfaceTargetUnsafe::RawHandle {
                    raw_display_handle: Some(
                        RawDisplayHandle::Android(AndroidDisplayHandle::new()),
                    ),
                    raw_window_handle: RawWindowHandle::AndroidNdk(AndroidNdkWindowHandle::new(
                        window.ptr().cast(),
                    )),
                })
            }
            .map_err(|error| format!("no {backend:?} surface: {error}"))?;
            let started = Instant::now();
            let gpu = match kept {
                Some(kept) if kept.adapter.is_surface_supported(&surface) => kept,
                _ => {
                    let adapter = pollster::block_on(instance.request_adapter(
                        &wgpu::RequestAdapterOptions {
                            power_preference: wgpu::PowerPreference::HighPerformance,
                            compatible_surface: Some(&surface),
                            ..Default::default()
                        },
                    ))
                    .map_err(|error| format!("no {backend:?} adapter: {error}"))?;
                    let (device, queue) =
                        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                            label: Some("concat spike"),
                            required_limits: adapter.limits(),
                            memory_hints: concat_render::memory::hints(),
                            ..Default::default()
                        }))
                        .map_err(|error| format!("no device: {error}"))?;
                    // Counted, so the compositor fails a frame drawn under
                    // an error no scope caught; three such in a row send
                    // the preview down the ladder like any failed draw.
                    let uncaught = Arc::new(AtomicU64::new(0));
                    let counted = Arc::clone(&uncaught);
                    device.on_uncaptured_error(Arc::new(move |error: wgpu::Error| {
                        counted.fetch_add(1, Ordering::Relaxed);
                        log::error!("the preview's GPU refused a drawing: {error}");
                    }));
                    let lost = Arc::new(AtomicBool::new(false));
                    let noting = Arc::clone(&lost);
                    device.set_device_lost_callback(move |reason, message| {
                        log::error!("the preview's GPU device was lost ({reason:?}): {message}");
                        noting.store(true, Ordering::Relaxed);
                    });
                    let monitor = Monitor::with_gpu_watching(
                        device.clone(),
                        queue.clone(),
                        Arc::clone(&lost),
                        uncaught,
                    )
                    .from_light_copies();
                    Device {
                        instance: instance.clone(),
                        adapter,
                        device,
                        queue,
                        monitor,
                        backend,
                        lost,
                    }
                }
            };
            let info = gpu.adapter.get_info();
            let capabilities = surface.get_capabilities(&gpu.adapter);
            let format = capabilities
                .formats
                .iter()
                .copied()
                .find(|format| !format.is_srgb())
                .or_else(|| capabilities.formats.first().copied())
                .ok_or_else(|| "the surface offers no format".to_owned())?;
            let mut config = surface
                .get_default_config(&gpu.adapter, width.max(1), height.max(1))
                .ok_or_else(|| "the adapter cannot draw on this surface".to_owned())?;
            config.format = format;
            config.present_mode = wgpu::PresentMode::Fifo;
            surface.configure(&gpu.device, &config);

            let device = &gpu.device;
            let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("spike blit"),
                source: wgpu::ShaderSource::Wgsl(BLIT.into()),
            });
            let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("spike blit"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Float { filterable: true },
                            view_dimension: wgpu::TextureViewDimension::D2,
                            multisampled: false,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                        count: None,
                    },
                ],
            });
            let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("spike blit"),
                bind_group_layouts: &[Some(&layout)],
                immediate_size: 0,
            });
            let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("spike blit"),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("vs"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(if format.is_srgb() {
                        "fs_linear"
                    } else {
                        "fs_plain"
                    }),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            });
            let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("spike blit"),
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                ..Default::default()
            });
            let described = format!(
                "gpu: {} ({:?}, {:?}, {:?}) surface {}x{} up in {:.0} ms",
                info.name,
                info.backend,
                info.device_type,
                format,
                config.width,
                config.height,
                started.elapsed().as_secs_f64() * 1000.0
            );
            log::info!("{described}");
            Ok(GpuTarget {
                gpu,
                failures: 0,
                surface,
                config,
                pipeline,
                layout,
                sampler,
                described,
                _window: window,
            })
        }

        fn broken(&self) -> bool {
            self.gpu.lost.load(Ordering::Relaxed) || self.failures >= FAILURES
        }

        fn draw(&mut self, doc: &Doc, at: f64, draw: Draw) -> Drawn {
            lose_when_asked(&self.gpu.device);
            // The driver's word that the device is gone arrives when the
            // device is polled; without this a draw on a lost device fails
            // in whichever step touches it first and never says why.
            let _ = self.gpu.device.poll(wgpu::PollType::Poll);
            if self.gpu.lost.load(Ordering::Relaxed) {
                return Err("the GPU device was lost".to_owned());
            }
            let spec = spec(doc, at, (self.config.width, self.config.height), draw);
            let started = Instant::now();
            // A frame that cannot be read is the footage's failure, not
            // the device's, and does not count against it.
            let sources =
                self.gpu
                    .monitor
                    .frame_sources(Arc::clone(&doc.clips), &doc.frame, spec)?;
            let decoded = started.elapsed();
            let drawing = Instant::now();
            let drawn = self.blit(doc, &sources, spec);
            match &drawn {
                Ok(()) => self.failures = 0,
                Err(_) => self.failures += 1,
            }
            drawn.map(|()| Shown {
                decode: decoded,
                draw: drawing.elapsed(),
                exact: sources.exact(),
                picture: sources
                    .plan()
                    .layers
                    .iter()
                    .filter_map(|layer| layer.source.as_ref())
                    .fold(0, |all, source| {
                        all.rotate_left(7) ^ Arc::as_ptr(source) as usize
                    }),
            })
        }

        /// Draws the frame `sources` make onto the surface.
        fn blit(
            &mut self,
            doc: &Doc,
            sources: &concat_export::PreviewSources,
            spec: concat_host::preview::FrameSpec,
        ) -> Result<(), String> {
            let texture = self.gpu.monitor.texture_of(sources, spec)?;
            let frame = match self.surface.get_current_texture() {
                wgpu::CurrentSurfaceTexture::Success(frame)
                | wgpu::CurrentSurfaceTexture::Suboptimal(frame) => frame,
                wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                    self.surface.configure(&self.gpu.device, &self.config);
                    return Err("the surface was outdated; reconfigured".to_owned());
                }
                other => return Err(format!("no surface texture: {other:?}")),
            };
            let view = frame
                .texture
                .create_view(&wgpu::TextureViewDescriptor::default());
            let picture = texture.create_view(&wgpu::TextureViewDescriptor::default());
            let bind = self
                .gpu
                .device
                .create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("spike blit"),
                    layout: &self.layout,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: wgpu::BindingResource::TextureView(&picture),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: wgpu::BindingResource::Sampler(&self.sampler),
                        },
                    ],
                });
            let mut encoder =
                self.gpu
                    .device
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                        label: Some("spike blit"),
                    });
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("spike blit"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                // Letterboxed: the frame's shape, centred in the surface.
                let (sw, sh) = (self.config.width as f32, self.config.height as f32);
                let (width, height) = doc.size();
                let aspect = width as f32 / height as f32;
                let (w, h) = if sw / sh > aspect {
                    (sh * aspect, sh)
                } else {
                    (sw, sw / aspect)
                };
                pass.set_viewport((sw - w) / 2.0, (sh - h) / 2.0, w, h, 0.0, 1.0);
                pass.set_pipeline(&self.pipeline);
                pass.set_bind_group(0, &bind, &[]);
                pass.draw(0..3, 0..1);
            }
            self.gpu.queue.submit([encoder.finish()]);
            self.gpu.queue.present(frame);
            Ok(())
        }
    }

    /// For trying the fall back on a phone or an emulator: each new value
    /// of the system property `debug.concat.lose_gpu`
    /// (`adb shell setprop debug.concat.lose_gpu 1`, then 2, ...) destroys
    /// the preview's device once, as a driver that gives up would. Only the
    /// shell may set a `debug.` property.
    fn lose_when_asked(device: &wgpu::Device) {
        unsafe extern "C" {
            /// Bionic's reader of a system property: the value's length,
            /// at most PROP_VALUE_MAX - 1 bytes and a nul.
            fn __system_property_get(
                name: *const std::ffi::c_char,
                value: *mut std::ffi::c_char,
            ) -> std::ffi::c_int;
        }
        static SEEN: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
        let name = c"debug.concat.lose_gpu";
        let mut value = [0u8; 92];
        // SAFETY: the buffer is PROP_VALUE_MAX (92) bytes, as the call needs.
        let length = unsafe { __system_property_get(name.as_ptr(), value.as_mut_ptr().cast()) };
        if length <= 0 {
            return;
        }
        let value = String::from_utf8_lossy(&value[..length as usize]).into_owned();
        let mut seen = SEEN.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if seen.as_deref() == Some(value.as_str()) {
            return;
        }
        let first = seen.is_none();
        *seen = Some(value);
        // The value there at start is the one before this process, not a
        // request of its own.
        if !first {
            log::warn!("debug.concat.lose_gpu: destroying the preview's device as asked");
            device.destroy();
        }
    }

    impl CpuTarget {
        fn draw(&mut self, doc: &Doc, at: f64, draw: Draw) -> Drawn {
            // The frame comes back as bytes, which say nothing of whether
            // they are the ones asked for.
            let draw = if draw == Draw::Near {
                Draw::Exact
            } else {
                draw
            };
            let spec = spec(doc, at, self.size, draw);
            let size = (spec.width, spec.height);
            let started = Instant::now();
            let rgba = self
                .monitor
                .frame(Arc::clone(&doc.clips), &doc.frame, spec)?;
            let decoded = started.elapsed();
            let drawing = Instant::now();
            if self.geometry != size {
                self.window
                    .set_buffers_geometry(
                        size.0 as i32,
                        size.1 as i32,
                        Some(HardwareBufferFormat::R8G8B8A8_UNORM),
                    )
                    .map_err(|error| format!("set geometry: {error}"))?;
                self.geometry = size;
            }
            let mut buffer = self
                .window
                .lock(None)
                .map_err(|error| format!("lock: {error}"))?;
            let (width, height, stride) = (buffer.width(), buffer.height(), buffer.stride());
            let row = (size.0 as usize).min(width) * 4;
            let bits = buffer.bits().cast::<u8>();
            for y in 0..(size.1 as usize).min(height) {
                let from = &rgba[y * size.0 as usize * 4..][..row];
                // SAFETY: the locked buffer is stride * height pixels of
                // four bytes; `row` is at most `width` pixels of a line.
                unsafe {
                    std::ptr::copy_nonoverlapping(from.as_ptr(), bits.add(y * stride * 4), row);
                }
            }
            drop(buffer);
            Ok(Shown {
                decode: decoded,
                draw: drawing.elapsed(),
                exact: true,
                picture: 0,
            })
        }
    }
}

/// Off Android there is no Surface to draw on; the engine still opens,
/// imports and plays, which is what the host tests exercise.
#[cfg(not(target_os = "android"))]
mod target {
    use concat_host::preview::Monitor;

    use super::{Doc, Drawn};

    pub enum Target {}

    impl Target {
        pub fn attach(_: u64, _: u32, _: u32, _: &str) -> Result<Target, String> {
            Err("there is no Surface to draw on off Android".to_owned())
        }
        pub fn describe(&self) -> String {
            match *self {}
        }
        pub fn monitor(&self) -> &Monitor {
            match *self {}
        }
        pub fn release_surface(self) -> Option<()> {
            match self {}
        }
        pub fn prefetch(&self, _: &Doc, _: f64) {
            match *self {}
        }
        pub fn requests(&self, _: &Doc, _: f64) -> Vec<concat_media::FrameRequest> {
            match *self {}
        }
        pub fn draw(&mut self, _: &Doc, _: f64, _: super::Draw) -> Drawn {
            match *self {}
        }
    }

    /// Nothing to recover off Android.
    pub fn recover(slot: &mut Option<Target>) -> Option<String> {
        match slot {
            Some(target) => match *target {},
            None => None,
        }
    }
}

#[cfg(test)]
mod tests {
    /// Wherever in a frame the clock is read, the picture drawn and the one
    /// the frame before had decoded ahead are the same.
    #[test]
    fn a_playing_instant_stands_inside_its_frame() {
        for fps in [24.0, 30_000.0 / 1001.0, 30.0, 60.0] {
            for frame in 0..5000 {
                for into in [0.0, 0.3, 0.5, 0.9999] {
                    let at = super::on_a_frame((f64::from(frame) + into) / fps, fps);
                    assert_eq!((at * fps).floor(), f64::from(frame));
                    assert_eq!((at * fps).round(), f64::from(frame));
                    let next = (at + 1.0 / fps) * fps;
                    assert_eq!(next.round(), next.floor());
                }
            }
        }
        assert_eq!(super::on_a_frame(1.5, 0.0), 1.5);
    }

    #[test]
    fn a_frame_fits_its_surface_without_growing() {
        assert_eq!(super::fit((1920, 1080), (1080, 2000)), (1080, 608));
        assert_eq!(super::fit((1080, 1920), (1080, 1200)), (674, 1200));
        assert_eq!(super::fit((640, 360), (1080, 2000)), (640, 360));
    }

    #[test]
    fn a_hot_phone_plays_at_half_the_size_and_rests_at_the_whole() {
        let mut doc = super::Doc {
            clips: Default::default(),
            frame: concat_doc::model::Frame::hd(),
            easy: false,
            part: 1.0,
        };
        assert_eq!(doc.size_on((1080, 2000), true), (1080, 608));
        doc.easy = true;
        assert_eq!(doc.size_on((1080, 2000), true), (540, 304));
        assert_eq!(doc.size_on((1080, 2000), false), (1080, 608));
        doc.easy = false;
        doc.part = 0.75;
        assert_eq!(doc.size_on((1080, 2000), true), (810, 456));
        assert_eq!(doc.size_on((1080, 2000), false), (1080, 608));
    }

    /// Frames that take too long to draw make it smaller, one of them alone
    /// does not; quick ones make it whole again, later each time that was
    /// too soon.
    #[test]
    fn a_phone_that_cannot_keep_up_draws_smaller() {
        use std::time::{Duration, Instant};
        let interval = Duration::from_millis(33);
        let (slow, quick) = (Duration::from_millis(30), Duration::from_millis(4));
        let mut relief = super::Relief::default();
        let mut now = Instant::now();
        let mut play = |relief: &mut super::Relief, draw: Duration, frames: u32| {
            for _ in 0..frames {
                now += interval;
                relief.after(draw, interval, now);
            }
            relief.part()
        };
        assert_eq!(play(&mut relief, quick, 100), 1.0);
        assert_eq!(play(&mut relief, slow, 1), 1.0, "one is an accident");
        play(&mut relief, quick, 5);
        assert_eq!(play(&mut relief, slow, 3), 0.75);
        assert_eq!(play(&mut relief, slow, 3), 0.5);
        assert_eq!(play(&mut relief, slow, 30), 0.35, "and no smaller");
        assert_eq!(play(&mut relief, quick, 70), 0.5, "up after two seconds");
        assert_eq!(play(&mut relief, slow, 3), 0.35);
        assert_eq!(play(&mut relief, quick, 70), 0.35, "not so soon again");
        assert_eq!(play(&mut relief, quick, 60), 0.5);
        assert_eq!(play(&mut relief, quick, 400), 1.0);
    }
}
