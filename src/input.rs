use matroska_demuxer::{MatroskaFile, TrackEntry, TrackType};
use mp4::{BoxHeader, BoxType, Mp4Reader, Mp4Track};
use rumpeg::{
    format::Stream, AudioParams, ChannelLayout, CodecId, CodecParams, Error, MediaType, Packet,
    PacketFlags, PixelFormat, Rational, Result, Timestamp, VideoParams,
};
use std::{
    fs::File,
    io::{BufReader, Read, Seek, SeekFrom},
    path::Path,
};

pub struct Input(Source);

enum Source {
    Mp4(Box<Movie>),
    Matroska(Box<Matroska>),
}

impl Input {
    pub fn open(path: &Path) -> Result<Self> {
        // Check the container before opening it. The generic input path can
        // read the whole file into memory, including for unknown extensions.
        let mut file = File::open(path)?;
        let mut header = [0; 8];
        file.read_exact(&mut header)?;
        file.rewind()?;
        let source = if header.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]) {
            Source::Matroska(Box::new(Matroska::open(file)?))
        } else if matches!(
            &header[4..],
            b"ftyp" | b"moov" | b"mdat" | b"free" | b"wide" | b"skip"
        ) {
            Source::Mp4(Box::new(Movie::open(file)?))
        } else {
            return Err(Error::unsupported("unsupported video container"));
        };
        Ok(Self(source))
    }

    pub fn streams(&self) -> &[Stream] {
        match &self.0 {
            Source::Mp4(movie) => &movie.streams,
            Source::Matroska(mkv) => &mkv.streams,
        }
    }

    pub fn best_stream(&self, media: MediaType) -> Option<&Stream> {
        self.streams().iter().find(|s| s.media_type == media)
    }

    pub fn read_packet(&mut self) -> Result<Packet> {
        match &mut self.0 {
            Source::Mp4(movie) => movie.read_packet(),
            Source::Matroska(mkv) => mkv.read_packet(),
        }
    }
}

struct Matroska {
    reader: MatroskaFile<BufReader<File>>,
    streams: Vec<Stream>,
    tracks: Vec<MkvTrack>,
}

struct MkvTrack {
    number: u64,
    delay: i64,
    default_duration: i64,
}

fn mkv_error(error: matroska_demuxer::DemuxError) -> Error {
    match error {
        matroska_demuxer::DemuxError::IoError(err) => Error::Io(err),
        _ => Error::invalid_data(error.to_string()),
    }
}

impl Matroska {
    fn open(file: File) -> Result<Self> {
        let reader = MatroskaFile::open(BufReader::new(file)).map_err(mkv_error)?;
        let scale = i32::try_from(reader.info().timestamp_scale().get())
            .map_err(|_| Error::invalid_data("invalid Matroska timestamp scale"))?;
        let time_base = Rational::new(scale, 1_000_000_000).reduce();
        let duration = reader
            .info()
            .duration()
            .filter(|n| n.is_finite() && *n > 0.0)
            .map(|n| n.round() as i64);
        // Block timestamps and segment duration use ticks. Track durations and
        // codec delays are always expressed in nanoseconds.
        let ticks = |ns: u64| (ns as f64 / scale as f64).round() as i64;
        let mut streams = Vec::new();
        let mut tracks = Vec::new();
        for kind in [TrackType::Video, TrackType::Audio] {
            let Some(track) = reader
                .tracks()
                .iter()
                .filter(|t| t.flag_enabled() && t.track_type() == kind)
                .min_by_key(|t| !t.flag_default())
            else {
                continue;
            };
            let mut params = mkv_params(track).ok_or_else(|| {
                Error::unsupported(format!("unsupported Matroska track {}", track.codec_id()))
            })?;
            params.extradata = track.codec_private().unwrap_or_default().to_vec();
            let mut stream = Stream::new(streams.len(), params);
            stream.time_base = time_base;
            stream.duration = duration;
            streams.push(stream);
            tracks.push(MkvTrack {
                number: track.track_number().get(),
                delay: ticks(track.codec_delay().unwrap_or_default()),
                default_duration: track.default_duration().map_or(0, |ns| ticks(ns.get())),
            });
        }
        Ok(Self {
            reader,
            streams,
            tracks,
        })
    }

    fn read_packet(&mut self) -> Result<Packet> {
        let mut frame = matroska_demuxer::Frame::default();
        while self.reader.next_frame(&mut frame).map_err(mkv_error)? {
            let Some(index) = self.tracks.iter().position(|t| t.number == frame.track) else {
                continue;
            };
            let track = &self.tracks[index];
            let mut packet = Packet::new(frame.data);
            packet.stream_index = index;
            let timestamp = i64::try_from(frame.timestamp)
                .map_err(|_| Error::invalid_data("invalid Matroska timestamp"))?;
            packet.pts = Timestamp::new(timestamp - track.delay);
            // Matroska stores blocks in decode order without separate DTS.
            packet.duration = frame
                .duration
                .and_then(|n| i64::try_from(n).ok())
                .unwrap_or(track.default_duration);
            if frame.is_keyframe == Some(true) {
                packet.flags.insert(PacketFlags::KEY);
            }
            return Ok(packet);
        }
        Err(Error::Eof)
    }
}

fn mkv_params(track: &TrackEntry) -> Option<CodecParams> {
    if track
        .content_encodings()
        .is_some_and(|items| !items.is_empty())
    {
        return None;
    }
    if track.track_type() == TrackType::Video {
        let video = track.video()?;
        let codec = match track.codec_id() {
            "V_MPEG4/ISO/AVC" => CodecId::H264,
            "V_MPEGH/ISO/HEVC" => CodecId::Hevc,
            "V_VP9" => CodecId::Vp9,
            "V_VP8" => CodecId::Vp8,
            "V_AV1" => CodecId::Av1,
            _ => return None,
        };
        let pix_fmt = match video.colour().and_then(|v| v.bits_per_channel()) {
            Some(10) => PixelFormat::Yuv420p10le,
            _ => PixelFormat::Yuv420p,
        };
        return Some(CodecParams::video_codec(
            codec,
            VideoParams {
                width: video.pixel_width().get().try_into().ok()?,
                height: video.pixel_height().get().try_into().ok()?,
                frame_rate: track.default_duration().map_or(Rational::new(0, 1), |ns| {
                    frame_rate(1, 1_000_000_000, ns.get())
                }),
                pix_fmt,
                ..Default::default()
            },
        ));
    }
    let audio = track.audio()?;
    let codec = match track.codec_id() {
        "A_OPUS" => CodecId::Opus,
        "A_AAC" | "A_AAC/MPEG2/LC" | "A_AAC/MPEG4/LC" | "A_AAC/MPEG2/Main" | "A_AAC/MPEG4/Main" => {
            CodecId::Aac
        }
        "A_MPEG/L3" => CodecId::Mp3,
        "A_FLAC" => CodecId::Flac,
        "A_PCM/INT/LIT" if audio.bit_depth()?.get() == 16 => CodecId::PcmS16Le,
        _ => return None,
    };
    let sample_rate = if codec == CodecId::Opus {
        48_000
    } else {
        audio.sampling_frequency().round() as u32
    };
    if sample_rate == 0 {
        return None;
    }
    Some(CodecParams::audio_codec(
        codec,
        AudioParams {
            sample_rate,
            layout: ChannelLayout::new(audio.channels().get().try_into().ok()?),
            ..Default::default()
        },
    ))
}

struct Movie {
    reader: Mp4Reader<BufReader<File>>,
    streams: Vec<Stream>,
    cursors: Vec<TrackCursor>,
}

struct TrackCursor {
    id: u32,
    next: u32,
    count: u32,
    dts: i64,
    scale: u32,
}

fn invalid() -> Error {
    Error::invalid_data("invalid MP4 track")
}

fn mp4_error(e: mp4::Error) -> Error {
    Error::invalid_data(e.to_string())
}

impl Movie {
    fn open(file: File) -> Result<Self> {
        let size = file.metadata()?.len();
        let mut file = BufReader::new(file);
        let mut configs = Vec::new();
        scan_boxes(&mut file, size, 0, &mut configs)?;
        file.rewind()?;
        let reader = Mp4Reader::read_header(file, size).map_err(mp4_error)?;
        if configs.len() != reader.moov.traks.len()
            || configs.len() != reader.tracks().len()
            || reader.timescale() == 0
        {
            return Err(invalid());
        }
        let mut tracks: Vec<_> = reader.moov.traks.iter().zip(configs).collect();
        // Prefer enabled tracks, preserving the order in the file within each group.
        tracks.sort_by_key(|(t, _)| t.tkhd.flags & 1 == 0);
        let mut streams = Vec::new();
        let mut cursors = Vec::new();
        let mut unsupported_audio = None;
        for (trak, config) in tracks {
            let track = reader
                .tracks()
                .get(&trak.tkhd.track_id)
                .ok_or_else(invalid)?;
            if streams.iter().any(|s: &Stream| {
                (config.is_some() && s.media_type == MediaType::Video)
                    || (matches!(track.track_type(), Ok(mp4::TrackType::Audio))
                        && s.media_type == MediaType::Audio)
            }) {
                continue;
            }
            let count = track.sample_count();
            if count == 0 {
                continue;
            }
            let mut params = if let Some((codec, data)) = config {
                let mut p = CodecParams::video_codec(
                    codec,
                    VideoParams {
                        width: track.width().into(),
                        height: track.height().into(),
                        ..Default::default()
                    },
                );
                p.extradata = data;
                p
            } else if matches!(track.track_type(), Ok(mp4::TrackType::Audio)) {
                match aac_params(track) {
                    Ok(params) => params,
                    Err(err) => {
                        unsupported_audio = Some(err);
                        continue;
                    }
                }
            } else {
                continue;
            };
            let scale = track.timescale();
            let duration = validate_timing(track)?;
            if let Some(video) = params.video_mut() {
                video.frame_rate = frame_rate(count, scale, duration);
            }
            let mut stream = Stream::new(streams.len(), params);
            stream.time_base = Rational::new(1, scale as i32);
            stream.nb_frames = Some(count.into());
            stream.duration = Some(duration as i64);
            let m = &trak.tkhd.matrix;
            let rotate = match (m.a.signum(), m.b.signum(), m.c.signum(), m.d.signum()) {
                (0, 1, -1, 0) => "90",
                (-1, 0, 0, -1) => "180",
                (0, -1, 1, 0) => "270",
                _ => "0",
            };
            if rotate != "0" {
                stream.metadata.push(("rotate".into(), rotate.into()));
            }
            streams.push(stream);
            cursors.push(TrackCursor {
                id: track.track_id(),
                next: 1,
                count,
                scale,
                dts: edit_offset(track, reader.timescale())?,
            });
        }
        if let Some(err) = unsupported_audio {
            if !streams.iter().any(|s| s.media_type == MediaType::Audio) {
                return Err(err);
            }
        }
        Ok(Self {
            reader,
            streams,
            cursors,
        })
    }

    fn read_packet(&mut self) -> Result<Packet> {
        // Interleave by decode time without buffering samples from other tracks.
        let (index, cursor) = self
            .cursors
            .iter_mut()
            .enumerate()
            .filter(|(_, c)| c.next <= c.count)
            .min_by(|(_, a), (_, b)| {
                (i128::from(a.dts) * i128::from(b.scale))
                    .cmp(&(i128::from(b.dts) * i128::from(a.scale)))
            })
            .ok_or(Error::Eof)?;
        let sample = self
            .reader
            .read_sample(cursor.id, cursor.next)
            .map_err(mp4_error)?
            .ok_or_else(invalid)?;
        let mut packet = Packet::new(sample.bytes.to_vec());
        packet.stream_index = index;
        packet.dts = Timestamp::new(cursor.dts);
        packet.pts = Timestamp::new(
            cursor
                .dts
                .checked_add(sample.rendering_offset.into())
                .ok_or_else(invalid)?,
        );
        packet.duration = sample.duration.into();
        if sample.is_sync {
            packet.flags.insert(PacketFlags::KEY);
        }
        cursor.next += 1;
        cursor.dts = cursor
            .dts
            .checked_add(packet.duration)
            .ok_or_else(invalid)?;
        Ok(packet)
    }
}

fn aac_params(track: &Mp4Track) -> Result<CodecParams> {
    let stsd = &track.trak.mdia.minf.stbl.stsd;
    let esds = stsd
        .mp4a
        .as_ref()
        .and_then(|mp4a| mp4a.esds.as_ref())
        .ok_or_else(|| Error::unsupported("missing MP4 audio configuration"))?;
    let decoder = &esds.es_desc.dec_config;
    let asc = &decoder.dec_specific;
    if !matches!(decoder.object_type_indication, 0x40 | 0x66..=0x68) || asc.profile != 2 {
        return Err(Error::unsupported("expected AAC-LC"));
    }
    // The sample entry often says stereo even when the AudioSpecificConfig says mono.
    let channels = match asc.chan_conf {
        1..=6 => u16::from(asc.chan_conf),
        7 => 8,
        _ => return Err(Error::unsupported("AAC channel configuration")),
    };
    let mut params = CodecParams::audio_codec(
        CodecId::Aac,
        AudioParams {
            sample_rate: track.sample_freq_index().map_err(mp4_error)?.freq(),
            layout: ChannelLayout::new(channels),
            frame_size: 1024,
            ..Default::default()
        },
    );
    params.extradata = vec![
        (asc.profile << 3) | (asc.freq_index >> 1),
        (asc.freq_index << 7) | (asc.chan_conf << 3),
    ];
    params.bit_rate = decoder.avg_bitrate.into();
    Ok(params)
}

// Mp4Reader indexes these tables when reading each sample. Reject missing
// timing entries, zero-sized chunks and excessive allocations before decoding.
fn validate_timing(track: &Mp4Track) -> Result<u64> {
    let table = &track.trak.mdia.minf.stbl;
    let sizes = &table.stsz;
    if track.timescale() == 0
        || track.timescale() > i32::MAX as u32
        || sizes.sample_count == u32::MAX
        || sizes.sample_size > 64 << 20
        || sizes.sample_sizes.iter().any(|&n| n > 64 << 20)
        || table
            .stsc
            .entries
            .iter()
            .any(|e| e.first_chunk == 0 || e.samples_per_chunk == 0)
    {
        return Err(invalid());
    }
    let mut count = 0u32;
    let mut duration = 0u64;
    for e in &table.stts.entries {
        count = count.checked_add(e.sample_count).ok_or_else(invalid)?;
        duration += u64::from(e.sample_count) * u64::from(e.sample_delta);
    }
    if count != sizes.sample_count || duration == 0 || duration > i64::MAX as u64 {
        return Err(invalid());
    }
    Ok(duration)
}

fn frame_rate(count: u32, scale: u32, duration: u64) -> Rational {
    let frames = u64::from(count) * u64::from(scale);
    let (mut a, mut b) = (frames, duration);
    while b > 0 {
        (a, b) = (b, a % b);
    }
    match (i32::try_from(frames / a), i32::try_from(duration / a)) {
        (Ok(n), Ok(d)) => Rational::new(n, d),
        _ => Rational::new(
            (frames as f64 * 1000.0 / duration as f64).round() as i32,
            1000,
        )
        .reduce(),
    }
}

fn edit_offset(track: &Mp4Track, movie_scale: u32) -> Result<i64> {
    let Some(list) = track.trak.edts.as_ref().and_then(|e| e.elst.as_ref()) else {
        return Ok(0);
    };
    let mut offset = 0i128;
    for entry in &list.entries {
        let time = if list.version == 0 {
            entry.media_time as i32 as i64
        } else {
            entry.media_time as i64
        };
        if time != -1 {
            offset -= i128::from(time);
            break;
        }
        offset += i128::from(entry.segment_duration) * i128::from(track.timescale())
            / i128::from(movie_scale);
    }
    offset.try_into().map_err(|_| invalid())
}

// mp4 0.14 retains only the version byte of hvcC. Preserve complete decoder
// configuration records, seeking past mdat regardless of the file's size.
type VideoConfig = Option<(CodecId, Vec<u8>)>;

fn scan_boxes(
    file: &mut BufReader<File>,
    end: u64,
    depth: usize,
    tracks: &mut Vec<VideoConfig>,
) -> Result<()> {
    use BoxType::*;
    while file.stream_position()? < end {
        let header = BoxHeader::read(file).map_err(mp4_error)?;
        if header.size == 0 && depth == 0 && header.name == MdatBox {
            break;
        }
        let length = header.size.checked_sub(8).ok_or_else(invalid)?;
        let next = file
            .stream_position()?
            .checked_add(length)
            .filter(|&n| n <= end)
            .ok_or_else(invalid)?;
        match (depth, header.name) {
            (0, MoofBox) => return Err(Error::unsupported("fragmented MP4")),
            (0, MoovBox | EmsgBox | FtypBox) if length > 64 << 20 => return Err(invalid()),
            (1, TrakBox) => {
                if tracks.len() >= 256 {
                    return Err(invalid());
                }
                tracks.push(None);
                scan_boxes(file, next, depth + 1, tracks)?;
            }
            (0, MoovBox) | (2, MdiaBox) | (3, MinfBox) | (4, StblBox) => {
                scan_boxes(file, next, depth + 1, tracks)?;
            }
            (5, StsdBox) => {
                file.seek_relative(8)?; // full box header and entry count
                scan_boxes(file, next, depth + 1, tracks)?;
            }
            (6, Avc1Box | Hev1Box | UnknownBox(0x68766331 | 0x61766333)) => {
                file.seek_relative(78)?; // visual sample entry, including hvc1 and avc3
                scan_boxes(file, next, depth + 1, tracks)?;
            }
            (7, AvcCBox | HvcCBox) => {
                if length > 1 << 20 {
                    return Err(invalid());
                }
                let mut data = vec![0; length as usize];
                file.read_exact(&mut data)?;
                let codec = if header.name == AvcCBox {
                    CodecId::H264
                } else {
                    CodecId::Hevc
                };
                *tracks.last_mut().ok_or_else(invalid)? = Some((codec, data));
            }
            _ => {}
        }
        file.seek(SeekFrom::Start(next))?;
    }
    Ok(())
}
