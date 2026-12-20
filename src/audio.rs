use crate::{
    output::{AudioTiming, Writer},
    transcode,
};
use anyhow::{bail, ensure, Context, Result};
use mp4::{AacConfig, ChannelConfig, Mp4Sample, SampleFreqIndex, TrackConfig};
use ruaac::{AacEncoder, EncoderOptions, ENCODER_DELAY};
use rumpeg::{
    codec, format::Stream, AudioParams, ChannelLayout, Frame, Packet, Rational, SampleFormat,
};

const BITRATE: u32 = 160_000;
const FRAME: usize = 1024;

// Encode a frame at a time so two long jobs never accumulate a movie's worth of PCM.
pub struct Audio {
    stream: Stream,
    decoder: codec::DecoderContext,
    encoder: AacEncoder,
    params: AudioParams,
    pcm: Vec<f32>,
    planar: Vec<f32>,
    start: Option<i64>,
    samples: u64,
    clock: u64,
    padding: u64,
}

impl Audio {
    pub fn new(stream: Stream, writer: &mut Writer<'_>) -> Result<Self> {
        let source = stream
            .codec_params
            .audio()
            .context("missing audio parameters")?;
        let channels = source.layout.channels;
        ensure!(
            (1..=6).contains(&channels),
            "unsupported audio channel count"
        );
        let frequency = (0..=12)
            .filter_map(|i| SampleFreqIndex::try_from(i).ok())
            .find(|f| {
                f.freq() == source.sample_rate
                    && f.freq() < 65_536
                    && f.freq() * 6 * u32::from(channels) >= BITRATE
            })
            .unwrap_or(SampleFreqIndex::Freq48000);
        let params = AudioParams {
            sample_fmt: SampleFormat::F32,
            sample_rate: frequency.freq(),
            layout: ChannelLayout::new(channels),
            frame_size: FRAME as u32,
        };
        let options =
            EncoderOptions::new(params.sample_rate, usize::from(channels)).bitrate(BITRATE);
        let mut track = TrackConfig::from(AacConfig {
            bitrate: BITRATE,
            freq_index: frequency,
            chan_conf: ChannelConfig::try_from(channels as u8)?,
            ..Default::default()
        });
        track.timescale = params.sample_rate;
        writer.add_track(&track)?;
        Ok(Self {
            decoder: codec::open_decoder(&stream.codec_params)?,
            encoder: AacEncoder::new(&options)?,
            params,
            stream,
            pcm: Vec::new(),
            planar: Vec::new(),
            start: None,
            samples: 0,
            clock: 0,
            padding: 0,
        })
    }

    pub fn index(&self) -> usize {
        self.stream.index
    }

    pub fn timing(&self, video_origin: i64, video_scale: u32) -> AudioTiming {
        let origin = Rational::new(1, video_scale as i32).rescale(video_origin, self.time_base());
        AudioTiming {
            offset: self.start.unwrap_or(0).saturating_sub(origin),
            samples: self.samples.saturating_sub(self.padding),
            priming: ENCODER_DELAY as u64,
        }
    }

    fn time_base(&self) -> Rational {
        Rational::new(1, self.params.sample_rate as i32)
    }

    pub fn feed(&mut self, packet: Option<&Packet>, writer: &mut Writer<'_>) -> Result<()> {
        let channels = usize::from(self.params.layout.channels);
        for frame in transcode::decode(&mut self.decoder, packet)? {
            let Frame::Audio(audio) = frame else {
                bail!("expected audio")
            };
            let base = self.time_base();
            if self.start.is_none() {
                self.start = Some(if audio.pts.is_none() {
                    0
                } else {
                    self.stream.time_base.rescale(audio.pts.0, base)
                });
            }
            let pcm = rumpeg::resample::transform(&audio, &self.params)?;
            self.pcm.extend(
                pcm.data()
                    .chunks_exact(4)
                    .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])),
            );
            self.samples += u64::from(pcm.samples);
            // A short final sample in an MP4 can contain a full AAC frame.
            self.padding = packet
                .filter(|p| p.duration > 0)
                .map(|p| self.stream.time_base.rescale(p.duration, base))
                .filter(|&n| n > 0)
                .map_or(0, |n| u64::from(pcm.samples).saturating_sub(n as u64));
            while self.pcm.len() >= FRAME * channels {
                self.encode(FRAME, writer)?;
            }
        }
        if packet.is_none() {
            ensure!(self.samples > 0, "no audio samples decoded");
            if !self.pcm.is_empty() {
                self.encode(self.pcm.len() / channels, writer)?;
            }
            let mut bytes = Vec::new();
            while self.encoder.finish(&mut bytes)? {
                self.write(std::mem::take(&mut bytes), writer)?;
            }
            ensure!(self.clock > 0, "no audio samples encoded");
        }
        Ok(())
    }

    fn encode(&mut self, samples: usize, writer: &mut Writer<'_>) -> Result<()> {
        let channels = usize::from(self.params.layout.channels);
        let count = samples * channels;
        self.planar.clear();
        for c in 0..channels {
            self.planar
                .extend(self.pcm[c..count].iter().step_by(channels));
        }
        self.pcm.drain(..count);
        let mut bytes = Vec::new();
        if self.encoder.encode(&self.planar, &mut bytes)? {
            self.write(bytes, writer)?;
        }
        Ok(())
    }

    fn write(&mut self, bytes: Vec<u8>, writer: &mut Writer<'_>) -> Result<()> {
        // Keep stts consistent with the edit list so a second conversion
        // cannot reintroduce trailing silence from the AAC padding.
        let end = self.samples - self.padding + ENCODER_DELAY as u64;
        let duration = end.saturating_sub(self.clock).min(FRAME as u64);
        ensure!(duration > 0, "empty AAC packet");
        writer.write_sample(
            2,
            &Mp4Sample {
                start_time: self.clock,
                duration: duration as u32,
                rendering_offset: 0,
                is_sync: true,
                bytes: bytes.into(),
            },
        )?;
        self.clock += duration;
        Ok(())
    }
}
