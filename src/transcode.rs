use crate::{
    audio::Audio,
    input::Input,
    media,
    output::{self, Writer},
};
use anyhow::{bail, ensure, Context, Result};
use mp4::{AvcConfig, Mp4Sample, TrackConfig};
use rumpeg::{
    codec::{self, DecoderContext, EncoderContext},
    format::Stream,
    h264, CodecId, CodecParams, Error, Frame, MediaType, Packet, PacketFlags, PixelFormat,
    VideoFrame, VideoParams,
};
use std::{
    fs::File,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

const VIDEO_CLOCK: u32 = 90_000;
// Rescale absolute timestamps before subtracting. Rounding each frame interval
// independently would add over a second per hour at 60000/1001 fps.
fn video_tick(pts: i64, base: rumpeg::Rational) -> i64 {
    base.rescale(pts, rumpeg::Rational::new(1, VIDEO_CLOCK as i32))
}

struct Video {
    encoder: EncoderContext,
    decoder: DecoderContext,
    rotation: u16,
    pending: Vec<VideoFrame>,
    clock: u64,
    origin: Option<i64>,
    interval: u32,
    stream: Stream,
}

impl Video {
    fn new(stream: Stream, writer: &mut Writer<'_>) -> Result<Self> {
        let rotation = media::rotation(&stream);
        let source = stream
            .codec_params
            .video()
            .context("missing video parameters")?;
        let (mut w, mut h) = (source.width, source.height);
        if matches!(rotation, 90 | 270) {
            std::mem::swap(&mut w, &mut h);
        }
        ensure!(
            w > 0 && h > 0 && w < u16::MAX as u32 && h < u16::MAX as u32,
            "invalid video dimensions"
        );
        let fps = source.frame_rate.as_f64();
        let fps = if fps > 0.0 { fps } else { 25.0 };
        let video = VideoParams {
            width: w.next_multiple_of(2),
            height: h.next_multiple_of(2),
            frame_rate: source.frame_rate,
            ..Default::default()
        };
        let mut params = CodecParams::video_codec(CodecId::H264, video.clone());
        params.quality = 23; // Rumpeg maps this to QP, not libx264 CRF.
        params.encode_preset = "balanced".into();
        params.gop_size = (fps * 2.0).round().clamp(1.0, 250.0) as u32;
        let encoder = codec::open_encoder(&params)?;
        let config = h264::AvcDecoderConfig::from_avcc(&encoder.params().extradata)?;
        let mut track = TrackConfig::from(AvcConfig {
            width: video.width as u16,
            height: video.height as u16,
            seq_param_set: config.sps_list.into_iter().next().context("missing SPS")?,
            pic_param_set: config.pps_list.into_iter().next().context("missing PPS")?,
        });
        track.timescale = VIDEO_CLOCK;
        writer.add_track(&track)?;
        Ok(Self {
            decoder: codec::open_decoder(&stream.codec_params)?,
            encoder,
            rotation,
            pending: Vec::new(),
            clock: 0,
            origin: None,
            interval: ((VIDEO_CLOCK as f64 / fps).round() as u32).max(1),
            stream,
        })
    }

    fn push(&mut self, frame: Frame) -> Result<()> {
        let Frame::Video(video) = frame else {
            bail!("expected video")
        };
        // H.264 decoder returns pictures in decode order. Keep a bounded
        // presentation queue for reference frames that precede B pictures.
        let i = self.pending.partition_point(|f| f.pts <= video.pts);
        self.pending.insert(i, video);
        Ok(())
    }

    fn write_one(&mut self, writer: &mut Writer<'_>) -> Result<()> {
        let frame = self.pending.remove(0);
        let tick = |pts| video_tick(pts, self.stream.time_base);
        self.origin.get_or_insert_with(|| {
            if frame.pts.is_none() {
                0
            } else {
                tick(frame.pts.0)
            }
        });
        let duration = self
            .pending
            .first()
            .filter(|next| !frame.pts.is_none() && !next.pts.is_none())
            .and_then(|next| tick(next.pts.0).checked_sub(tick(frame.pts.0)))
            .and_then(|ticks| u32::try_from(ticks).ok())
            .filter(|ticks| *ticks > 0)
            .unwrap_or(self.interval);
        let frame = media::orient(to_yuv420(frame)?, self.rotation)?;
        let params = self
            .encoder
            .params()
            .video()
            .context("missing output dimensions")?;
        ensure!(
            (frame.width, frame.height) == (params.width, params.height),
            "video dimensions changed during encoding"
        );
        let packets = self.encoder.encode(&Frame::Video(frame))?;
        // The selected low-delay encoder produces exactly one packet per picture.
        ensure!(packets.len() == 1, "unexpected H.264 frame count");
        let packet = &packets[0];
        writer.write_sample(
            1,
            &Mp4Sample {
                start_time: self.clock,
                duration,
                rendering_offset: 0,
                is_sync: packet.flags.contains(PacketFlags::KEY),
                bytes: h264::annexb_to_avcc_sample(packet.data.as_slice()).into(),
            },
        )?;
        self.clock += u64::from(duration);
        Ok(())
    }
}

fn to_yuv420(frame: VideoFrame) -> Result<VideoFrame> {
    let frame = if frame.format == PixelFormat::Yuv420p {
        frame
    } else {
        rumpeg::scale::convert_frame(&frame, PixelFormat::Yuv420p)?
    };
    if frame.width % 2 == 0 && frame.height % 2 == 0 {
        return Ok(frame);
    }
    let mut padded = VideoFrame::alloc(
        PixelFormat::Yuv420p,
        frame.width.next_multiple_of(2),
        frame.height.next_multiple_of(2),
    );
    for plane in 0..3 {
        let stride = padded.strides[plane];
        let rows = frame.planes[plane]
            .as_slice()
            .chunks_exact(frame.strides[plane]);
        let out = padded.planes[plane].make_mut();
        out.fill(if plane == 0 { 16 } else { 128 });
        for (source, target) in rows.zip(out.chunks_exact_mut(stride)) {
            target[..source.len()].copy_from_slice(source);
        }
    }
    padded.pts = frame.pts;
    Ok(padded)
}

pub(crate) fn decode(decoder: &mut DecoderContext, packet: Option<&Packet>) -> Result<Vec<Frame>> {
    if let Some(p) = packet {
        return Ok(decoder.decode(p)?);
    }
    decoder.send_eof()?;
    let mut frames = Vec::new();
    loop {
        match decoder.receive_frame() {
            Ok(frame) => frames.push(frame),
            Err(Error::NeedMoreData | Error::TryAgain | Error::Eof) => return Ok(frames),
            Err(e) => return Err(e.into()),
        }
    }
}

pub fn convert(
    input: &Path,
    file: &mut File,
    cancelled: &AtomicBool,
    mut progress: impl FnMut(f64),
) -> Result<()> {
    let running = || !cancelled.load(Ordering::Acquire);
    ensure!(running(), "cancelled");
    let mut source = Input::open(input)?;
    let stream = source
        .best_stream(MediaType::Video)
        .context("missing video")?
        .clone();
    let audio_stream = source.best_stream(MediaType::Audio).cloned();
    let samples = stream
        .nb_frames
        .unwrap_or(0)
        .saturating_add(audio_stream.as_ref().and_then(|s| s.nb_frames).unwrap_or(0));
    let reserve = (4096 + samples.saturating_mul(10).min(32 << 20)).next_multiple_of(4096);
    let mut writer = output::start(file, reserve)?;
    let mut video = Video::new(stream, &mut writer)?;
    let mut audio = audio_stream
        .map(|s| Audio::new(s, &mut writer))
        .transpose()?;
    let mut last = Instant::now();
    loop {
        ensure!(running(), "cancelled");
        let packet = match source.read_packet() {
            Ok(packet) => Some(packet),
            Err(Error::Eof) => None,
            Err(err) => return Err(err.into()),
        };
        if packet
            .as_ref()
            .is_none_or(|p| p.stream_index == video.stream.index)
        {
            for frame in decode(&mut video.decoder, packet.as_ref())? {
                video.push(frame)?;
            }
            let keep = if packet.is_none() {
                0
            } else if video.stream.codec_params.codec_id == CodecId::H264 {
                16
            } else {
                1
            };
            while video.pending.len() > keep {
                ensure!(running(), "cancelled");
                video.write_one(&mut writer)?;
                if last.elapsed() >= Duration::from_millis(100) || video.pending.is_empty() {
                    progress(video.clock as f64 / VIDEO_CLOCK as f64);
                    last = Instant::now();
                }
            }
        }
        if let Some(audio) = &mut audio {
            if packet
                .as_ref()
                .is_none_or(|p| p.stream_index == audio.index())
            {
                audio.feed(packet.as_ref(), &mut writer)?;
            }
        }
        if packet.is_none() {
            break;
        }
    }
    ensure!(video.clock > 0, "empty video");
    video.encoder.send_eof()?;
    ensure!(
        matches!(
            video.encoder.receive_packet(),
            Err(Error::Eof | Error::NeedMoreData)
        ),
        "unexpected delayed frame"
    );
    ensure!(running(), "cancelled");
    let timing = audio
        .as_ref()
        .map(|a| a.timing(video.origin.unwrap_or(0), VIDEO_CLOCK));
    output::finish(writer, reserve, timing)
}

#[test]
fn fractional_frame_intervals_do_not_accumulate_drift() {
    let ts = |n| video_tick(n, rumpeg::Rational::new(1001, 60_000));
    let ticks: i64 = (0..60_000).map(|n| ts(n + 1) - ts(n)).sum();
    assert_eq!(ticks, 1001 * i64::from(VIDEO_CLOCK));
}
