use serde::Serialize;
use serde_json::Value;
use std::{
    fs,
    io::{self, Read},
    path::Path,
    process::{Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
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

pub fn tool_command(path: &Path) -> Command {
    let mut command = Command::new(path);
    command.stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    command
}

// Inspection tools should never hold up cancellation or close indefinitely.
pub fn capture(
    command: &mut Command,
    cancelled: impl Fn() -> bool,
) -> io::Result<(ExitStatus, Vec<u8>)> {
    const MAX_OUTPUT: u64 = 4 * 1024 * 1024;
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let stdout = child.stdout.take().unwrap();
    let reader = thread::spawn(move || {
        let mut data = Vec::new();
        stdout.take(MAX_OUTPUT + 1).read_to_end(&mut data)?;
        if data.len() as u64 > MAX_OUTPUT {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "미디어 정보가 너무 큽니다.",
            ));
        }
        Ok(data)
    });
    let start = Instant::now();
    let status = loop {
        if cancelled() {
            break Err(io::ErrorKind::Interrupted.into());
        }
        if start.elapsed() > Duration::from_secs(30) {
            break Err(io::ErrorKind::TimedOut.into());
        }
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) => thread::sleep(Duration::from_millis(20)),
            Err(e) => break Err(e),
        }
    };
    if status.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    let data = reader
        .join()
        .map_err(|_| io::Error::other("미디어 정보 읽기 실패"))?;
    Ok((status?, data?))
}

pub fn probe(
    ffprobe: &Path,
    input: &Path,
    cancelled: impl Fn() -> bool,
) -> Result<MediaInfo, String> {
    let metadata = fs::metadata(input).map_err(|e| format!("입력 파일을 열 수 없습니다. {e}"))?;
    if !metadata.is_file() {
        return Err("동영상 파일을 선택해 주세요.".into());
    }

    let mut command = tool_command(ffprobe);
    command
        .args(["-v", "error", "-protocol_whitelist", "file", "-of", "json"])
        .arg("-show_entries")
        .arg(concat!(
            "format=format_name,duration:",
            "stream=index,codec_type,codec_name,width,height,duration,avg_frame_rate,r_frame_rate:",
            "stream_disposition=default,attached_pic,timed_thumbnails,still_image:",
            "stream_side_data=rotation:stream_tags=rotate"
        ))
        .arg("-i")
        .arg(input);
    let (status, stdout) = capture(&mut command, cancelled).map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => {
            "ffprobe를 찾을 수 없습니다. FFmpeg 설치를 확인해 주세요.".into()
        }
        _ => format!("ffprobe를 실행할 수 없습니다. {e}"),
    })?;
    if !status.success() {
        return Err("동영상을 읽을 수 없습니다. 파일 형식과 손상 여부를 확인해 주세요.".into());
    }
    let data = serde_json::from_slice(&stdout)
        .map_err(|_| "동영상 정보를 해석할 수 없습니다.".to_string())?;
    parse_info(&data, metadata.len())
}

fn parse_info(data: &Value, size: u64) -> Result<MediaInfo, String> {
    const NO_VIDEO: &str = "동영상 트랙이 없는 파일입니다.";
    let format = &data["format"];
    let name = format["format_name"].as_str().unwrap_or_default();
    if matches!(name, "image2" | "image2pipe") || name.ends_with("_pipe") {
        return Err(NO_VIDEO.into());
    }
    let streams = data["streams"].as_array().ok_or(NO_VIDEO)?;
    let select = |kind: &str| {
        streams
            .iter()
            .filter(|s| s["codec_type"] == kind)
            .filter(|s| {
                ["attached_pic", "timed_thumbnails", "still_image"]
                    .iter()
                    .all(|key| s["disposition"][*key] != 1)
            })
            .min_by_key(|s| s["disposition"]["default"] != 1)
    };
    let video = select("video").ok_or(NO_VIDEO)?;
    let audio = select("audio");
    let number = |v: &Value| u32::try_from(v.as_u64()?).ok();
    let dimension = |v: &Value| {
        number(v)
            .filter(|&n| n > 0)
            .ok_or("영상 크기를 확인할 수 없습니다.")
    };
    let mut width = dimension(&video["width"])?;
    let mut height = dimension(&video["height"])?;
    let rotation = video["side_data_list"]
        .as_array()
        .and_then(|items| items.iter().find_map(|item| item["rotation"].as_i64()))
        .or_else(|| video["tags"]["rotate"].as_str()?.parse().ok())
        .unwrap_or(0);
    if rotation.rem_euclid(180) == 90 {
        std::mem::swap(&mut width, &mut height);
    }

    let duration = [&format["duration"], &video["duration"]]
        .into_iter()
        .filter_map(|v| v.as_str()?.parse::<f64>().ok())
        .find(|d| d.is_finite() && *d > 0.0);
    let fps = [&video["avg_frame_rate"], &video["r_frame_rate"]]
        .into_iter()
        .filter_map(|v| {
            let (num, den) = v.as_str()?.split_once('/')?;
            Some(num.parse::<f64>().ok()? / den.parse::<f64>().ok()?)
        })
        .find(|f| f.is_finite() && *f > 0.0);
    let codec = |s: &Value| s["codec_name"].as_str().unwrap_or("unknown").to_owned();
    let index = |s: &Value| number(&s["index"]).ok_or("미디어 트랙을 확인할 수 없습니다.");
    Ok(MediaInfo {
        width,
        height,
        duration,
        video_codec: codec(video),
        audio_codec: audio.map(codec),
        size,
        fps,
        video_index: index(video)?,
        audio_index: audio.map(index).transpose()?,
    })
}

pub fn progress_seconds(line: &str) -> Option<f64> {
    let micros = line
        .trim()
        .strip_prefix("out_time_us=")?
        .parse::<i64>()
        .ok()?;
    Some(micros.max(0) as f64 / 1_000_000.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn skips_cover_art_and_uses_default_audio_and_display_rotation() {
        let data = json!({
            "format": {"duration": "25.5"},
            "streams": [
                {"index": 0, "codec_type":"video", "disposition": {"attached_pic": 1}},
                {"index": 1, "codec_type":"audio", "codec_name":"mp3"},
                {"index": 2, "codec_type":"video", "codec_name":"h264", "width":1920, "height":1080,
                 "side_data_list":[{"rotation":-90}], "avg_frame_rate":"30000/1001"},
                {"index": 3, "codec_type":"audio", "codec_name":"aac", "disposition":{"default":1}}
            ]
        });
        let info = parse_info(&data, 456).unwrap();
        assert_eq!((info.video_index, info.audio_index), (2, Some(3)));
        assert_eq!(info.audio_codec.as_deref(), Some("aac"));
        assert_eq!((info.width, info.height), (1080, 1920));
        assert_eq!(info.fps, Some(30000.0 / 1001.0));
        assert_eq!(info.duration, Some(25.5));
        assert_eq!(info.size, 456);
    }

    #[test]
    fn supports_silent_video_with_unknown_duration() {
        let data = json!({
            "format": {"duration":"N/A"},
            "streams": [{"index":0, "codec_type":"video", "width":640, "height":360,
                         "avg_frame_rate":"0/0", "r_frame_rate":"25/1"}]
        });
        let info = parse_info(&data, 1).unwrap();
        assert_eq!(info.fps, Some(25.0));
        assert_eq!(info.audio_index, None);
        assert_eq!(info.audio_codec, None);
        assert_eq!(info.duration, None);
    }

    #[test]
    fn rejects_audio_with_only_cover_art_and_still_images() {
        let mut data = json!({"streams": [
            {"index":0, "codec_type":"audio"},
            {"index":1, "codec_type":"video", "width":256, "height":256,
             "disposition":{"attached_pic":1}}
        ]});
        assert!(parse_info(&data, 123).is_err());
        data["streams"][1]["disposition"]["attached_pic"] = json!(0);
        data["format"] = json!({"format_name":"png_pipe"});
        assert!(parse_info(&data, 123).is_err());
    }

    #[test]
    fn parses_only_ffmpeg_progress_microseconds() {
        assert_eq!(progress_seconds("out_time_us=1250000\r\n"), Some(1.25));
        assert_eq!(progress_seconds("out_time_us=-1000"), Some(0.0));
        assert_eq!(progress_seconds("out_time_us=N/A"), None);
        assert_eq!(progress_seconds("out_time_ms=1250000"), None);
        assert_eq!(progress_seconds("progress=end"), None);
    }
}
