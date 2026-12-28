// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

//! What the models cost on the machine they run on: a phone, mostly. Run by
//! hand, with `CONCAT_DEVICE_SAMPLE` a 4K video, `CONCAT_DEVICE_SONG` a
//! song and `CONCAT_DEVICE_DATA` a folder to keep the models and masks in.

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use concat_doc::model::Subject;
use concat_host::cutout::{AnalyseRequest, Cutouts, Progress};

fn given(name: &str) -> PathBuf {
    std::env::var_os(name)
        .unwrap_or_else(|| panic!("{name} is not set"))
        .into()
}

#[test]
#[ignore = "a measurement, on a device and a file given by hand"]
fn finding_people() {
    // As the app does: the video chip reads.
    concat_media::set_hardware_decode(true);
    let (sample, data) = (given("CONCAT_DEVICE_SAMPLE"), given("CONCAT_DEVICE_DATA"));
    let project = data.join(format!("project-{}", std::process::id()));
    std::fs::create_dir_all(&project).expect("a project folder");
    let seconds = 8.0;
    let request = AnalyseRequest {
        project: project.clone(),
        media_path: sample.to_string_lossy().into_owned(),
        subject: Subject::Person,
        still: false,
        media_size: (3840, 2160),
        ranges: vec![(0.0, seconds)],
    };
    let begun = Instant::now();
    let mut ready = None;
    let made = Cutouts::new(&data)
        .analyse(&request, &mut |step| {
            if matches!(step, Progress::Analysing(_)) && ready.is_none() {
                ready = Some(begun.elapsed());
            }
        })
        .expect("masks");
    let ready = ready.unwrap_or_default();
    let took = begun.elapsed() - ready;
    eprintln!(
        "{made} masks for {seconds} s of video in {took:.2?} ({:.0} ms each), the model ready in {ready:.2?}",
        took.as_secs_f64() * 1000.0 / made.max(1) as f64,
    );
    std::fs::remove_dir_all(&project).expect("the folder goes");
}

#[test]
#[ignore = "a measurement, on a device and a file given by hand"]
fn hearing_beats() {
    let begun = Instant::now();
    let beats = concat_speech::beats::analyse_file(
        &given("CONCAT_DEVICE_SONG"),
        None,
        &AtomicBool::new(false),
        |_| {},
    )
    .expect("beats");
    eprintln!(
        "{} beats, tempo {:?}, in {:.0} s of sound, heard in {:.2?}",
        beats.beats.len(),
        beats.tempo,
        beats.seconds,
        begun.elapsed()
    );
}
