use crate::{
    encoder::{Encoder, Outcome},
    inspect_video, media, suggest_outputs,
};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Barrier,
    thread,
};
use tempfile::tempdir;

// Independent, generated media. No external codec tools are needed at test time.
const AV: &[u8] = include_bytes!("../tests/fixtures/av.mp4");
const SILENT: &[u8] = include_bytes!("../tests/fixtures/silent.webm");

fn fixture(folder: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let file = folder.join(name);
    fs::write(&file, bytes).unwrap();
    file
}

#[test]
fn transcodes_and_decodes_mp4_with_audio() {
    let dir = tempdir().unwrap();
    let input = fixture(dir.path(), "한글 원본.mp4", AV);
    let selection = inspect_video(&input, || false).unwrap();
    assert!(selection.thumbnail.unwrap().starts_with("/9j/"));
    assert!(selection.info.audio_codec.is_some());
    let output = selection.output;
    let mut progress = Vec::new();
    let result = Encoder::default()
        .encode(&input, &output, |s| progress.push(s))
        .unwrap();
    let info = media::probe(&output, || false).unwrap();
    eprintln!("MP4 output {info:?} progress {progress:?}");
    assert_eq!(result, Outcome::Completed);
    assert_eq!(info.video_codec, "h264");
    assert_eq!(info.audio_codec.as_deref(), Some("aac"));
    assert_eq!((info.width, info.height), (96, 64));
    assert!((info.duration.unwrap() - 1.0).abs() < 0.01);
    assert!(progress.len() > 1 && progress.windows(2).all(|pair| pair[0] <= pair[1]));
    let bytes = fs::read(&output).unwrap();
    let position = |key: &[u8]| bytes.windows(4).position(|b| b == key).unwrap();
    assert!(position(b"moov") < position(b"mdat"));
    let movie =
        mp4::Mp4Reader::read_header(std::io::Cursor::new(&bytes), bytes.len() as u64).unwrap();
    let audio = &movie.moov.traks[1];
    let edits = &audio.edts.as_ref().unwrap().elst.as_ref().unwrap().entries;
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0].segment_duration, u64::from(movie.timescale()));
    assert_eq!(edits[0].media_time, 1024 + ruaac::ENCODER_DELAY as u64);
    let second = dir.path().join("second.mp4");
    assert_eq!(
        Encoder::default().encode(&output, &second, |_| {}).unwrap(),
        Outcome::Completed
    );
    let reader = mp4::Mp4Reader::read_header(
        fs::File::open(&second).unwrap(),
        fs::metadata(&second).unwrap().len(),
    )
    .unwrap();
    assert_eq!(
        reader.moov.traks[1].tkhd.duration,
        u64::from(reader.timescale())
    );
}

#[test]
fn silent_webm_keeps_resolution_and_has_no_audio() {
    let dir = tempdir().unwrap();
    let input = fixture(dir.path(), "silent.webm", SILENT);
    let selection = inspect_video(&input, || false).unwrap();
    assert!(selection.thumbnail.is_some());
    let output = selection.output;
    Encoder::default().encode(&input, &output, |_| {}).unwrap();
    let info = media::probe(&output, || false).unwrap();
    eprintln!("WebM -> MP4 {info:?}");
    assert_eq!(info.video_codec, "h264");
    assert_eq!(info.audio_index, None);
    assert_eq!((info.width, info.height), (80, 54));
    assert!((info.duration.unwrap() - 1.0).abs() < 0.01);
}

#[test]
fn names_are_unique_across_directories_and_reserved_paths() {
    let dir = tempdir().unwrap();
    let path = dir.path();
    fixture(path, "a_encoded.mp4", b"existing");
    let names = suggest_outputs(
        vec![path.join("1/a.mp4"), path.join("2/a.mkv")],
        Some(path.to_owned()),
        Some(vec![path.join("a_encoded_2.mp4")]),
    )
    .unwrap();
    assert_eq!(
        names,
        vec![path.join("a_encoded_3.mp4"), path.join("a_encoded_4.mp4")]
    );
}

#[test]
fn cancels_both_jobs_and_retries_without_leftovers() {
    let dir = tempdir().unwrap();
    let input = fixture(dir.path(), "source.mp4", AV);
    let encoder = Encoder::default();
    let ready = Barrier::new(3);
    let resume = Barrier::new(3);
    thread::scope(|scope| {
        let spawn = |name: &'static str| {
            let input = &input;
            let encoder = &encoder;
            let ready = &ready;
            let resume = &resume;
            let path = dir.path().join(name);
            scope.spawn(move || {
                let outcome = encoder
                    .encode(input, &path, |seconds| {
                        if seconds == 0.0 {
                            ready.wait();
                            resume.wait();
                        }
                    })
                    .unwrap();
                assert_eq!(outcome, Outcome::Cancelled);
                assert!(!path.exists());
            })
        };
        spawn("a.mp4");
        spawn("b.mp4");
        ready.wait();
        let third = encoder.encode(&input, &dir.path().join("c.mp4"), |_| {});
        encoder.cancel();
        resume.wait();
        assert!(third.is_err());
    });
    assert!(!encoder.is_busy());
    let output = dir.path().join("retry.mp4");
    let outcome = encoder
        .encode(&input, &output, |s| {
            if s > 0.0 {
                encoder.cancel()
            }
        })
        .unwrap();
    assert_eq!(outcome, Outcome::Cancelled);
    assert_eq!(dir.path().read_dir().unwrap().count(), 1);
    assert_eq!(
        encoder.encode(&input, &output, |_| {}).unwrap(),
        Outcome::Completed
    );
}

#[test]
fn protects_existing_and_late_created_outputs_even_on_errors() {
    let dir = tempdir().unwrap();
    let input = fixture(dir.path(), "source.mp4", AV);
    let invalid = fixture(dir.path(), "bad.mp4", b"bad");
    let output = dir.path().join("output.mp4");
    let encoder = Encoder::default();
    assert!(encoder.encode(&invalid, &output, |_| {}).is_err());
    assert!(encoder
        .encode(&input, &output, |s| if s > 0.0 {
            fs::write(&output, b"another file").unwrap()
        })
        .is_err());
    assert!(encoder.encode(&input, &output, |_| {}).is_err());
    assert_eq!(fs::read(&output).unwrap(), b"another file");
    assert_eq!(dir.path().read_dir().unwrap().count(), 3);
}
