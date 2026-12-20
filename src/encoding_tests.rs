use crate::{
    encoder::{Encoder, Outcome, Tools},
    media::probe,
};
use std::{fs, path::Path, process::Command};
use tempfile::tempdir;

fn make_input(tools: &Tools, path: &Path, video: &str, options: &[&str]) {
    let result = Command::new(&tools.ffmpeg)
        .args(["-nostdin", "-v", "error", "-f", "lavfi", "-i", video])
        .args(options)
        .args(["-threads:v", "2"])
        .arg(path)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "임시 영상 생성 실패. {}",
        String::from_utf8_lossy(&result.stderr)
    );
}

#[test]
fn encodes_video_and_audio_and_reports_progress() {
    let tools = Tools::discover();
    let dir = tempdir().unwrap();
    let input = dir.path().join("원본 영상.mkv");
    let output = dir.path().join("인코딩 결과.mp4");
    make_input(
        &tools,
        &input,
        "testsrc2=size=320x180:rate=24:duration=1",
        &[
            "-f",
            "lavfi",
            "-i",
            "sine=duration=1",
            "-c:v",
            "ffv1",
            "-c:a",
            "pcm_s16le",
        ],
    );
    let mut progress = Vec::new();
    let outcome = Encoder::default()
        .encode(&tools, &input, &output, |s| progress.push(s))
        .unwrap();
    assert_eq!(outcome, Outcome::Completed);
    let info = probe(&tools.ffprobe, &output, || false).unwrap();
    eprintln!("한글 경로 변환 결과 {info:?}, 진행 시간 {progress:?}");
    assert!(progress.iter().any(|&s| s > 0.0));
    assert_eq!(info.video_codec, "h264");
    assert_eq!(info.audio_codec.as_deref(), Some("aac"));
    assert_eq!((info.width, info.height), (320, 180));
    assert!((0.9..1.2).contains(&info.duration.unwrap()));

    let decoded = Command::new(&tools.ffmpeg)
        .args(["-nostdin", "-v", "error", "-xerror", "-i"])
        .arg(&output)
        .args(["-f", "null", "-"])
        .output()
        .unwrap();
    assert!(
        decoded.status.success(),
        "{}",
        String::from_utf8_lossy(&decoded.stderr)
    );
}

#[test]
fn cancels_without_leftovers_then_encodes_silent_odd_size_video() {
    let tools = Tools::discover();
    let encoder = Encoder::default();
    let dir = tempdir().unwrap();
    let input = dir.path().join("long.mkv");
    let output = dir.path().join("result.mp4");
    make_input(
        &tools,
        &input,
        "testsrc2=size=640x360:rate=30:duration=30",
        &["-c:v", "mpeg4", "-q:v", "5"],
    );
    let mut request = None;
    let outcome = encoder
        .encode(&tools, &input, &output, |seconds| {
            if seconds > 0.0 && request.is_none() {
                eprintln!("진행 시간 {seconds:.3}초에 취소 요청");
                request = Some(encoder.cancel());
            }
        })
        .unwrap();
    assert_eq!(request, Some(Ok(())));
    assert_eq!(outcome, Outcome::Cancelled);
    assert!(!output.exists());
    assert_eq!(dir.path().read_dir().unwrap().count(), 1);

    let silent = dir.path().join("silent.mkv");
    make_input(
        &tools,
        &silent,
        "testsrc=size=161x91:rate=12:duration=1",
        &["-c:v", "ffv1", "-pix_fmt", "yuv444p"],
    );
    let outcome = encoder.encode(&tools, &silent, &output, |_| {}).unwrap();
    assert_eq!(outcome, Outcome::Completed);
    let info = probe(&tools.ffprobe, &output, || false).unwrap();
    eprintln!("취소 후 무음 영상 변환 결과 {info:?}");
    assert_eq!((info.width, info.height), (162, 92));
    assert_eq!(info.audio_index, None);
    assert_eq!(info.video_codec, "h264");
}

#[test]
fn failures_preserve_existing_files_and_remove_temporary_output() {
    let mut tools = Tools::discover();
    let encoder = Encoder::default();
    let dir = tempdir().unwrap();
    let input = dir.path().join("source.mkv");
    let existing = dir.path().join("existing.mp4");
    let output = dir.path().join("failed.mp4");
    make_input(
        &tools,
        &input,
        "testsrc2=size=160x90:duration=0.5",
        &["-c:v", "ffv1"],
    );
    fs::write(&existing, b"preserve").unwrap();
    let error = encoder
        .encode(&tools, &input, &existing, |_| {})
        .unwrap_err();
    eprintln!("기존 출력 보호 확인. {error}");
    assert_eq!(fs::read(&existing).unwrap(), b"preserve");
    let error = encoder
        .encode(&tools, &existing, &output, |_| {})
        .unwrap_err();
    eprintln!("손상된 입력 거부 확인. {error}");
    tools.ffmpeg = dir.path().join("missing-ffmpeg");
    let error = encoder.encode(&tools, &input, &output, |_| {}).unwrap_err();
    eprintln!("FFmpeg 실행 실패 처리 확인. {error}");
    assert!(!output.exists());
    assert_eq!(dir.path().read_dir().unwrap().count(), 2);
}

#[test]
fn previews_media_and_protects_files_created_during_encoding() {
    let tools = Tools::discover();
    let dir = tempdir().unwrap();
    let input = dir.path().join("영상.원본.mov");
    make_input(
        &tools,
        &input,
        "testsrc2=size=320x180:duration=1",
        &["-c:v", "mpeg4"],
    );
    fs::write(dir.path().join("영상.원본_encoded.mp4"), b"existing").unwrap();
    let selection = crate::inspect_video(&input, || false).unwrap();
    let output = selection.output;
    assert_eq!(output, dir.path().join("영상.원본_encoded_2.mp4"));
    assert!(selection.thumbnail.unwrap().starts_with("/9j/"));
    let encoder = Encoder::default();
    let result = encoder.encode(&tools, &input, &output, |seconds| {
        if seconds == 0.0 {
            return;
        }
        assert!(encoder.is_busy());
        assert!(encoder.encode(&tools, &input, &output, |_| {}).is_err());
        fs::write(&output, b"created while encoding").unwrap();
    });
    eprintln!("인코딩 중 생성된 파일 보호 확인. {result:?}");
    assert!(result.is_err());
    assert_eq!(fs::read(output).unwrap(), b"created while encoding");
    assert_eq!(dir.path().read_dir().unwrap().count(), 3);
    assert!(!encoder.is_busy());
}

#[test]
fn cancellation_while_reading_metadata_leaves_no_output() {
    let dir = tempdir().unwrap();
    let tools = Tools::discover();
    let encoder = Encoder::default();
    let input = dir.path().join("early.mkv");
    let output = dir.path().join("early.mp4");
    make_input(
        &tools,
        &input,
        "testsrc2=size=160x90:duration=1",
        &["-c:v", "ffv1"],
    );
    let outcome = encoder
        .encode(&tools, &input, &output, |progress| {
            assert_eq!(progress, 0.0);
            encoder.cancel().unwrap();
        })
        .unwrap();
    eprintln!("파일 분석 중 취소 결과 {outcome:?}");
    assert_eq!(outcome, Outcome::Cancelled);
    assert!(!output.exists());
    assert!(!encoder.is_busy());
}

#[test]
fn detects_each_missing_tool_and_explains_installation() {
    let tools = Tools::discover();
    tools.check().unwrap();

    let dir = tempdir().unwrap();
    let missing = dir.path().join("not-installed");
    for (ffmpeg, ffprobe, unavailable) in [
        (&missing, &tools.ffprobe, "ffmpeg"),
        (&tools.ffmpeg, &missing, "ffprobe"),
        (&missing, &missing, "ffmpeg"),
    ] {
        let warning = Tools {
            ffmpeg: ffmpeg.clone(),
            ffprobe: ffprobe.clone(),
        }
        .check()
        .unwrap_err();
        eprintln!("Installation warning: {warning}");
        let headline = warning.lines().next().unwrap();
        assert!(headline.contains(unavailable));
        assert_eq!(headline.contains("ffmpeg"), ffmpeg == &missing);
        assert_eq!(headline.contains("ffprobe"), ffprobe == &missing);
        assert!(warning.contains("설치") && warning.contains("PATH"));
    }
}

#[test]
fn batch_names_avoid_collisions_across_folders_and_extensions() {
    let dir = tempdir().unwrap();
    let path = dir.path();
    fs::write(path.join("영상_encoded.mp4"), b"existing").unwrap();
    let names = crate::suggest_outputs(
        vec![path.join("1/영상.ts"), path.join("2/영상.avi")],
        Some(path.to_owned()),
        Some(vec![path.join("영상_encoded_2.mp4")]),
    )
    .unwrap();
    assert_eq!(
        names,
        [
            path.join("영상_encoded_3.mp4"),
            path.join("영상_encoded_4.mp4")
        ]
    );
}

#[test]
fn limits_batch_to_two_cancels_both_and_retries() {
    use std::{sync::mpsc, thread, time::Duration};
    let dir = tempdir().unwrap();
    let path = dir.path();
    let input = path.join("sample.ts");
    let tools = Tools::discover();
    make_input(
        &tools,
        &input,
        "testsrc2=size=320x180:duration=1",
        &["-c:v", "mpeg2video"],
    );
    let encoder = Encoder::default();
    let (ready, received) = mpsc::channel();
    thread::scope(|scope| {
        let mut releases = Vec::new();
        for name in ["a.mp4", "b.mp4"] {
            let (release, wait) = mpsc::channel();
            releases.push(release);
            let ready = ready.clone();
            let (encoder, tools, input) = (&encoder, &tools, &input);
            scope.spawn(move || {
                let outcome = encoder.encode(tools, input, &path.join(name), |s| {
                    if s == 0.0 {
                        ready.send(()).unwrap();
                        wait.recv_timeout(Duration::from_secs(10)).unwrap();
                    }
                });
                assert_eq!(outcome, Ok(Outcome::Cancelled));
            });
        }
        for _ in 0..2 {
            received.recv_timeout(Duration::from_secs(5)).unwrap();
        }
        let third = encoder.encode(&tools, &input, &path.join("c.mp4"), |_| {});
        encoder.cancel().unwrap();
        for release in releases {
            release.send(()).unwrap();
        }
        assert!(third.is_err());
    });
    assert!(!encoder.is_busy());
    assert_eq!(path.read_dir().unwrap().count(), 1);
    let output = path.join("a.mp4");
    assert_eq!(
        encoder.encode(&tools, &input, &output, |_| {}),
        Ok(Outcome::Completed)
    );
    let info = probe(&tools.ffprobe, &output, || false).unwrap();
    eprintln!("MPEG-TS retry {info:?}");
    assert_eq!(info.video_codec, "h264");
}
