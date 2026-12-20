use anyhow::{ensure, Context, Result};
use mp4::{MoovBox, Mp4Config, Mp4Writer, ReadBox, WriteBox};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
};

pub type Writer<'a> = Mp4Writer<&'a mut File>;

// Leave space ahead of mdat for the MP4 index. The offsets written by
// Mp4Writer are absolute, so moving ftyp and moov here needs no index patch.
pub fn start(file: &mut File, reserve: u64) -> Result<Writer<'_>> {
    file.seek(SeekFrom::Start(reserve))?;
    let config = Mp4Config {
        major_brand: "isom".parse()?,
        minor_version: 512,
        compatible_brands: vec![
            "isom".parse()?,
            "iso2".parse()?,
            "avc1".parse()?,
            "mp41".parse()?,
        ],
        timescale: 1_000_000,
    };
    Ok(Mp4Writer::write_start(file, &config)?)
}

fn box_size(file: &mut File, pos: u64, kind: &[u8; 4]) -> Result<u64> {
    file.seek(SeekFrom::Start(pos))?;
    let mut header = [0; 8];
    file.read_exact(&mut header)?;
    ensure!(&header[4..] == kind, "unexpected MP4 box");
    let size = u32::from_be_bytes(header[..4].try_into()?) as u64;
    if size == 1 {
        file.read_exact(&mut header)?;
        return Ok(u64::from_be_bytes(header));
    }
    Ok(size)
}

pub struct AudioTiming {
    pub offset: i64,
    pub samples: u64,
    pub priming: u64,
}

// MP4 edit lists trim AAC startup delay and padding without discarding any
// samples needed by the decoder. An empty initial edit preserves a late start.
fn set_timing(index: &mut MoovBox, audio: Option<AudioTiming>) -> Result<()> {
    let scale = u64::from(index.mvhd.timescale);
    let mut duration = 0;
    for track in &mut index.traks {
        let media = &track.mdia.mdhd;
        let to_movie = |samples: u64| {
            samples
                .checked_mul(scale)
                .map(|n| n / u64::from(media.timescale))
                .context("invalid MP4 timestamp")
        };
        let mut length = to_movie(media.duration)?;
        if let Some(a) = audio.as_ref().filter(|_| track.tkhd.track_id == 2) {
            let skip = a.offset.min(0).unsigned_abs();
            ensure!(skip < a.samples, "audio ends before video starts");
            let delay = to_movie(a.offset.max(0) as u64)?;
            let visible = to_movie(a.samples - skip)?;
            let edits = track
                .edts
                .get_or_insert_default()
                .elst
                .get_or_insert_default();
            edits.version = 1;
            for (span, start) in [(delay, u64::MAX), (visible, a.priming + skip)] {
                if span > 0 {
                    edits.entries.push(Default::default());
                    let edit = edits.entries.last_mut().unwrap();
                    edit.segment_duration = span;
                    edit.media_time = start;
                    edit.media_rate = 1;
                }
            }
            length = visible + delay;
        }
        track.tkhd.duration = length;
        track.tkhd.version = u8::from(length > u64::from(u32::MAX));
        duration = duration.max(length);
    }
    index.mvhd.duration = duration;
    index.mvhd.version = u8::from(duration > u64::from(u32::MAX));
    Ok(())
}

pub fn finish(mut writer: Writer<'_>, reserve: u64, audio: Option<AudioTiming>) -> Result<()> {
    writer.write_end()?;
    let file = writer.into_writer();
    let ftyp_size = box_size(file, reserve, b"ftyp")?;
    let mdat = reserve + ftyp_size;
    let moov = mdat + box_size(file, mdat, b"mdat")?;
    let index_size = box_size(file, moov, b"moov")?;
    let mut index = MoovBox::read_box(&mut *file, index_size)?;
    set_timing(&mut index, audio)?;
    let mut bytes = Vec::new();
    index.write_box(&mut bytes)?;
    let mut header = vec![0; ftyp_size as usize];
    file.seek(SeekFrom::Start(reserve))?;
    file.read_exact(&mut header)?;
    // An unusually large index can stay at the end of the file.
    let mut free = reserve;
    if bytes.len() as u64 + 8 <= reserve {
        free -= bytes.len() as u64;
        header.extend(bytes);
        file.set_len(moov)?;
    } else {
        file.seek(SeekFrom::Start(moov))?;
        file.write_all(&bytes)?;
        file.set_len(moov + bytes.len() as u64)?;
    }
    file.rewind()?;
    file.write_all(&header)?;
    file.write_all(&u32::try_from(free)?.to_be_bytes())?;
    file.write_all(b"free")?;
    file.flush()?;
    Ok(())
}
