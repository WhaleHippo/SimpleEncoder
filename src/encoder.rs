use crate::{log_event, media};
use serde::Serialize;
use std::{
    collections::HashMap,
    env,
    io::{self, BufRead, BufReader, Read},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::Mutex,
    thread,
};
use tempfile::TempPath;

pub struct Tools {
    pub ffmpeg: PathBuf,
    pub ffprobe: PathBuf,
}

impl Tools {
    pub fn discover() -> Self {
        let executable = env::current_exe().ok();
        let resolve = |name: &str| {
            let file = format!("{name}{}", env::consts::EXE_SUFFIX);
            executable
                .as_ref()
                .map(|path| path.with_file_name(&file))
                .filter(|path| path.is_file())
                .unwrap_or_else(|| PathBuf::from(file))
        };
        Self {
            ffmpeg: resolve("ffmpeg"),
            ffprobe: resolve("ffprobe"),
        }
    }

    pub fn check(&self) -> Result<(), String> {
        use std::time::{Duration, Instant};
        let mut missing = Vec::new();
        for (name, path) in [("ffmpeg", &self.ffmpeg), ("ffprobe", &self.ffprobe)] {
            let start = Instant::now();
            let result = media::capture(media::tool_command(path).arg("-version"), || {
                start.elapsed() > Duration::from_secs(5)
            });
            match result {
                Ok((status, output))
                    if status.success()
                        && output.starts_with(format!("{name} version ").as_bytes()) =>
                {
                    continue
                }
                Ok((status, _)) => log_event(format!("{name} version check failed ({status})")),
                Err(error) => log_event(format!("{name} unavailable ({error})")),
            }
            missing.push(format!("{name}{}", env::consts::EXE_SUFFIX));
        }
        if missing.is_empty() {
            return Ok(());
        }
        #[cfg(windows)]
        let guide = "배포 ZIP의 압축을 모두 풀고 ffmpeg.exe와 ffprobe.exe를 앱과 같은 폴더에 두세요.\n\n직접 설치하려면 FFmpeg를 설치하고 bin 폴더를 PATH에 추가한 뒤 앱을 다시 시작하세요.";
        #[cfg(not(windows))]
        let guide = "패키지 관리자로 FFmpeg를 설치한 뒤 앱을 다시 시작하세요. ffmpeg와 ffprobe가 모두 PATH에 있어야 합니다.";
        Err(format!(
            "{} 실행에 실패했습니다.\n\n{guide}",
            missing.join(", ")
        ))
    }

    fn command(&self) -> Command {
        let mut command = media::tool_command(&self.ffmpeg);
        command.args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-protocol_whitelist",
            "file",
        ]);
        command
    }

    pub fn thumbnail(
        &self,
        input: &Path,
        info: &media::MediaInfo,
        cancelled: impl Fn() -> bool,
    ) -> Option<String> {
        use base64::{engine::general_purpose::STANDARD, Engine};
        let time = (info.duration.unwrap_or_default() * 0.1).min(10.0);
        let mut command = self.command();
        command
            .arg("-ss")
            .arg(time.to_string())
            .arg("-i")
            .arg(input)
            .arg("-map")
            .arg(format!("0:{}", info.video_index))
            .args([
                "-frames:v",
                "1",
                "-vf",
                "scale=480:270:force_original_aspect_ratio=decrease",
                "-c:v",
                "mjpeg",
                "-f",
                "image2pipe",
                "pipe:1",
            ]);
        let (status, stdout) = media::capture(&mut command, cancelled).ok()?;
        (status.success() && !stdout.is_empty()).then(|| STANDARD.encode(stdout))
    }
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    Completed,
    Cancelled,
}

#[derive(Default)]
struct Job {
    child: Option<Child>,
    cancelled: bool,
}

impl Drop for Job {
    fn drop(&mut self) {
        // An early return (including a failed reader or progress callback) must
        // release the process's handle before the temporary output is removed.
        if let Some(child) = &mut self.child {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[derive(Default)]
pub struct Encoder {
    active: Mutex<HashMap<String, Job>>,
}

impl Encoder {
    pub fn cancel(&self) -> Result<(), String> {
        let mut active = self.active.lock().unwrap();
        let mut result = Ok(());
        for job in active.values_mut() {
            job.cancelled = true;
            if let Some(child) = &mut job.child {
                if let Err(e) = child.kill() {
                    result = Err(format!("인코딩을 중단할 수 없습니다. {e}"));
                }
            }
        }
        result
    }

    pub fn is_busy(&self) -> bool {
        !self.active.lock().unwrap().is_empty()
    }

    pub fn encode(
        &self,
        tools: &Tools,
        input: &Path,
        output: &Path,
        progress: impl FnMut(f64),
    ) -> Result<Outcome, String> {
        if !input.is_absolute() || !output.is_absolute() {
            return Err("동영상과 저장 위치를 다시 선택해 주세요.".into());
        }
        if !output
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("mp4"))
        {
            return Err("출력 파일의 확장자는 .mp4여야 합니다.".into());
        }
        if output.try_exists().map_err(save_error)? {
            return Err(EXISTS.into());
        }
        let temp = tempfile::Builder::new()
            .prefix(".simple-encoder-")
            .suffix(".mp4")
            .tempfile_in(output.parent().unwrap())
            .map_err(save_error)?
            .into_temp_path();
        let key = crate::path_key(output);
        {
            let mut active = self.active.lock().unwrap();
            if active.contains_key(&key) {
                return Err(EXISTS.into());
            }
            if active.len() >= 2 {
                return Err("이미 두 파일을 인코딩하고 있습니다.".into());
            }
            active.insert(key.clone(), Job::default());
        }
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.transcode(&key, tools, input, &temp, progress)
        }))
        .unwrap_or_else(|_| Err("동영상 처리 중 오류가 발생했습니다.".into()));

        // Serialize cancellation and publication, including the last FFmpeg update.
        let mut active = self.active.lock().unwrap();
        let job = active.remove(&key).unwrap();
        if job.cancelled {
            return Ok(Outcome::Cancelled);
        }
        result?;
        temp.persist_noclobber(output)
            .map_err(|e| save_error(e.error))?;
        Ok(Outcome::Completed)
    }

    fn transcode(
        &self,
        key: &str,
        tools: &Tools,
        input: &Path,
        temp: &TempPath,
        mut progress: impl FnMut(f64),
    ) -> Result<(), String> {
        let cancelled = || self.active.lock().unwrap()[key].cancelled;
        progress(0.0);
        if cancelled() {
            return Ok(());
        }
        let info = media::probe(&tools.ffprobe, input, cancelled)?;

        let mut cmd = tools.command();
        cmd.args(["-xerror", "-nostats", "-progress", "pipe:1", "-i"])
            .arg(input)
            .arg("-map")
            .arg(format!("0:{}", info.video_index))
            .args([
                "-c:v",
                "libx264",
                "-preset",
                "medium",
                "-crf",
                "23",
                "-vf",
                "pad=ceil(iw/2)*2:ceil(ih/2)*2",
                "-pix_fmt",
                "yuv420p",
            ]);
        if let Some(index) = info.audio_index {
            cmd.arg("-map")
                .arg(format!("0:{index}"))
                .args(["-c:a", "aac", "-b:a", "160k"]);
        }
        // FFmpeg only ever writes to our fresh temporary file.
        cmd.args([
            "-movflags",
            "+faststart",
            "-abort_on",
            "empty_output_stream",
            "-y",
        ])
        .arg(temp)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
        let (stdout, stderr) = {
            let mut active = self.active.lock().unwrap();
            let job = active.get_mut(key).unwrap();
            if job.cancelled {
                return Ok(());
            }
            let mut child = cmd
                .spawn()
                .map_err(|e| format!("FFmpeg를 실행할 수 없습니다. {e}"))?;
            let streams = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
            job.child = Some(child);
            streams
        };

        // Drain both pipes concurrently. Keep diagnostics bounded even for corrupt sources.
        let errors = thread::spawn(move || {
            let mut data = Vec::new();
            let mut stderr = stderr;
            let _ = stderr.by_ref().take(4096).read_to_end(&mut data);
            let _ = io::copy(&mut stderr, &mut io::sink());
            String::from_utf8_lossy(&data).trim().to_owned()
        });
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Some(seconds) = media::progress_seconds(&line) {
                progress(seconds);
            }
        }
        let diagnostics = errors.join().unwrap_or_default();
        let mut active = self.active.lock().unwrap();
        let job = active.get_mut(key).unwrap();
        let status = job
            .child
            .as_mut()
            .unwrap()
            .wait()
            .map_err(|e| format!("인코딩 결과를 확인할 수 없습니다. {e}"))?;
        job.child = None;
        if !job.cancelled && !status.success() {
            log_event(format!("FFmpeg {status} {diagnostics}"));
            return Err("인코딩에 실패했습니다. 원본 파일과 저장 공간을 확인해 주세요.".into());
        }
        Ok(())
    }
}

const EXISTS: &str = "같은 이름의 파일이 있습니다. 다른 이름을 선택해 주세요.";

fn save_error(error: io::Error) -> String {
    if error.kind() == io::ErrorKind::AlreadyExists {
        EXISTS.into()
    } else {
        format!("파일을 저장할 수 없습니다. {error}")
    }
}
