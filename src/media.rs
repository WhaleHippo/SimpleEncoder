use crate::input::Input;
use base64::{engine::general_purpose::STANDARD, Engine};
use rumpeg::{
    codec, format::Stream, scale, CodecId, CodecParams, Error, Frame, MediaType, PixelFormat,
    VideoFrame, VideoParams,
};
use serde::Serialize;
use std::{
    fs,
    panic::{catch_unwind, AssertUnwindSafe},
    path::Path,
};

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaInfo {
    pub width: u32,
    pub height: u32,
    pub duration: Option<f64>,
    pub video_codec: String,
    pub audio_codec: Option<String>,
    pub size: u64,
    pub fps: Option<f64>,
    pub video_index: u32,
    pub audio_index: Option<u32>,
}

const CANCELLED: &str = "동영상 정보 읽기를 취소했습니다.";
const INVALID: &str = "동영상을 읽을 수 없습니다. 파일 형식과 손상 여부를 확인해 주세요.";
const NO_VIDEO: &str = "지원하는 동영상 트랙이 없습니다.";

pub fn probe(input: &Path, cancelled: impl Fn() -> bool) -> Result<MediaInfo, String> {
    if cancelled() {
        return Err(CANCELLED.into());
    }
    let metadata = fs::metadata(input).map_err(|e| format!("입력 파일을 열 수 없습니다. {e}"))?;
    if !metadata.is_file() || metadata.len() == 0 {
        return Err("비어 있지 않은 동영상 파일을 선택해 주세요.".into());
    }

    // A malformed container or bitstream must not unwind through the Tauri worker.
    catch_unwind(AssertUnwindSafe(|| {
        let source = Input::open(input).map_err(|err| {
            crate::log_event(format!("input open failed {err}"));
            match err {
                Error::Unsupported(_) | Error::ProbeFailed(_) => {
                    "지원하지 않는 파일 형식 또는 코덱입니다."
                }
                _ => INVALID,
            }
        })?;
        if cancelled() {
            return Err(CANCELLED.into());
        }
        let video = source.best_stream(MediaType::Video).ok_or(NO_VIDEO)?;
        media_info(video, source.best_stream(MediaType::Audio), metadata.len())
    }))
    .unwrap_or_else(|_| Err(INVALID.into()))
}

fn media_info(video: &Stream, audio: Option<&Stream>, size: u64) -> Result<MediaInfo, String> {
    let params = video.codec_params.video().ok_or(NO_VIDEO)?;
    if params.width == 0 || params.height == 0 {
        return Err("영상 크기를 확인할 수 없습니다.".into());
    }
    let rate = params.frame_rate.as_f64();
    let fps = (rate > 0.0).then_some(rate);
    let duration = video
        .duration
        .map(|ticks| ticks as f64 * video.time_base.as_f64())
        .filter(|&seconds| seconds > 0.0)
        .or_else(|| Some(video.nb_frames? as f64 / fps?))
        .filter(|&seconds| seconds.is_finite() && seconds > 0.0);
    let (width, height) = if matches!(rotation(video), 90 | 270) {
        (params.height, params.width)
    } else {
        (params.width, params.height)
    };
    let index = |s: &Stream| u32::try_from(s.index).map_err(|_| INVALID);
    Ok(MediaInfo {
        width,
        height,
        duration,
        video_codec: video.codec_params.codec_id.to_string(),
        audio_codec: audio.map(|s| s.codec_params.codec_id.to_string()),
        size,
        fps,
        video_index: index(video)?,
        audio_index: audio.map(index).transpose()?,
    })
}

pub fn rotation(stream: &Stream) -> u16 {
    stream
        .metadata
        .iter()
        .find(|(key, _)| key == "rotate")
        .and_then(|(_, value)| value.parse::<i32>().ok())
        .map(|degrees| degrees.rem_euclid(360) as u16)
        .filter(|&degrees| matches!(degrees, 90 | 180 | 270))
        .unwrap_or(0)
}

pub fn orient(frame: VideoFrame, degrees: u16) -> rumpeg::Result<VideoFrame> {
    // Rumpeg 0.1.5 maps "cclock" to (height - 1 - y, x), clockwise on screen.
    let filter = match degrees {
        90 => "transpose=cclock",
        180 => "hflip,vflip",
        270 => "transpose=clock",
        _ => return Ok(frame),
    };
    match rumpeg::filter::process(Frame::Video(frame), filter)? {
        Frame::Video(rotated) => Ok(rotated),
        _ => Err(Error::invalid_data("영상 회전 실패")),
    }
}

fn first_frame(
    source: &mut Input,
    video: &Stream,
    cancelled: &impl Fn() -> bool,
) -> Option<VideoFrame> {
    let mut decoder = codec::open_decoder(&video.codec_params).ok()?;
    // Bound the cost of looking for a preview in poorly interleaved or damaged files.
    for _ in 0..1024 {
        if cancelled() {
            return None;
        }
        match source.read_packet() {
            Ok(packet) if packet.stream_index == video.index => {
                decoder.send_packet(&packet).ok()?
            }
            Ok(_) => continue,
            Err(Error::Eof) => {
                decoder.send_eof().ok()?;
                break;
            }
            Err(_) => return None,
        }
        match decoder.receive_frame() {
            Ok(Frame::Video(frame)) => return Some(frame),
            Err(Error::NeedMoreData | Error::TryAgain) => continue,
            _ => return None,
        }
    }
    match decoder.receive_frame().ok()? {
        Frame::Video(frame) => Some(frame),
        _ => None,
    }
}

pub fn thumbnail(input: &Path, cancelled: impl Fn() -> bool) -> Option<String> {
    catch_unwind(AssertUnwindSafe(|| {
        if cancelled() {
            return None;
        }
        let mut source = Input::open(input).ok()?;
        let video = source.best_stream(MediaType::Video)?.clone();
        let frame = first_frame(&mut source, &video, &cancelled)?;
        drop(source);
        if cancelled() {
            return None;
        }
        let jpeg = preview_jpeg(&frame, rotation(&video))?;
        (!cancelled()).then(|| STANDARD.encode(jpeg.as_slice()))
    }))
    .ok()?
}

fn preview_jpeg(frame: &VideoFrame, degrees: u16) -> Option<rumpeg::Buffer> {
    let (max_width, max_height) = if matches!(degrees, 90 | 270) {
        (270.0, 480.0)
    } else {
        (480.0, 270.0)
    };
    let factor = (max_width / frame.width as f64)
        .min(max_height / frame.height as f64)
        .min(1.0);
    let rgb = scale::transform(
        frame,
        PixelFormat::Rgb24,
        (frame.width as f64 * factor).round().max(1.0) as u32,
        (frame.height as f64 * factor).round().max(1.0) as u32,
        scale::FilterMode::Bilinear,
    )
    .ok()?;
    let rgb = orient(rgb, degrees).ok()?;
    let params = VideoParams {
        width: rgb.width,
        height: rgb.height,
        pix_fmt: rgb.format,
        ..Default::default()
    };
    let mut encoder =
        codec::open_encoder(&CodecParams::video_codec(CodecId::Mjpeg, params)).ok()?;
    encoder.send_frame(&Frame::Video(rgb)).ok()?;
    Some(encoder.receive_packet().ok()?.data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rumpeg::{AudioParams, Rational};

    #[test]
    fn uses_stream_time_base_and_selected_track_indices() {
        let params = VideoParams {
            width: 1920,
            height: 1080,
            frame_rate: Rational::new(30000, 1001),
            ..Default::default()
        };
        let mut video = Stream::new(2, CodecParams::video_codec(CodecId::H264, params));
        video.time_base = Rational::new(1, 90_000);
        video.duration = Some(135_000);
        let audio = Stream::new(
            0,
            CodecParams::audio_codec(CodecId::Aac, AudioParams::default()),
        );
        let info = media_info(&video, Some(&audio), 456).unwrap();
        assert_eq!((info.video_index, info.audio_index), (2, Some(0)));
        assert_eq!(info.audio_codec.as_deref(), Some("aac"));
        assert_eq!(info.fps, Some(30000.0 / 1001.0));
        assert_eq!(info.duration, Some(1.5));
        assert_eq!(info.size, 456);

        video.duration = None;
        video.metadata.push(("rotate".into(), "-90".into()));
        let silent = media_info(&video, None, 123).unwrap();
        assert_eq!((silent.width, silent.height), (1080, 1920));
        assert_eq!(silent.audio_index, None);
        assert_eq!(silent.duration, None);
        video.nb_frames = Some(30);
        let estimated = media_info(&video, None, 123).unwrap();
        assert!((estimated.duration.unwrap() - 1.001).abs() < 1e-9);
    }

    #[test]
    fn orients_pixels_clockwise_in_display_coordinates() {
        let mut frame = VideoFrame::alloc(PixelFormat::Yuv420p, 4, 2);
        frame
            .plane_mut(0)
            .unwrap()
            .copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        for (degrees, expected) in [
            (90, [5, 1, 6, 2, 7, 3, 8, 4]),
            (180, [8, 7, 6, 5, 4, 3, 2, 1]),
            (270, [4, 8, 3, 7, 2, 6, 1, 5]),
        ] {
            let rotated = orient(frame.clone(), degrees).unwrap();
            assert_eq!(rotated.plane(0).unwrap(), expected);
        }
    }

    #[test]
    fn rejects_empty_input_and_honors_cancellation_before_open() {
        let empty = tempfile::NamedTempFile::new().unwrap();
        assert!(probe(empty.path(), || false).is_err());
        assert_eq!(probe(empty.path(), || true).unwrap_err(), CANCELLED);
        assert!(thumbnail(empty.path(), || true).is_none());
    }

    #[test]
    fn generates_a_proportional_jpeg_in_memory() {
        let frame = VideoFrame::alloc(PixelFormat::Yuv420p, 640, 360);
        let params = CodecParams::video_codec(CodecId::Mjpeg, VideoParams::default());
        let mut decoder = codec::open_decoder(&params).unwrap();
        for (angle, dimensions) in [(0, (480, 270)), (90, (152, 270))] {
            let jpeg = preview_jpeg(&frame, angle).unwrap();
            assert!(jpeg.starts_with(&[0xff, 0xd8, 0xff]));
            decoder.send_packet(&rumpeg::Packet::new(jpeg)).unwrap();
            let Frame::Video(result) = decoder.receive_frame().unwrap() else {
                panic!("JPEG 이미지 디코딩 실패");
            };
            assert_eq!((result.width, result.height), dimensions);
        }
    }
}
