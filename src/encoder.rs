use crate::{log_event, transcode};
use serde::Serialize;
use std::{
    io,
    panic::{catch_unwind, AssertUnwindSafe},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    Completed,
    Cancelled,
}

struct Job {
    output: PathBuf,
    cancelled: Arc<AtomicBool>,
}

#[derive(Default)]
pub struct Encoder {
    active: Mutex<Vec<Job>>,
}

const EXISTS: &str = "같은 이름의 파일이 있습니다. 다른 이름을 선택해 주세요.";

fn save_error(error: io::Error) -> String {
    if error.kind() == io::ErrorKind::AlreadyExists {
        EXISTS.into()
    } else {
        format!("파일을 저장할 수 없습니다. {error}")
    }
}

impl Encoder {
    pub fn cancel(&self) {
        for job in self.active.lock().unwrap().iter() {
            job.cancelled.store(true, Ordering::Release);
        }
    }

    pub fn is_busy(&self) -> bool {
        !self.active.lock().unwrap().is_empty()
    }

    pub fn encode(
        &self,
        input: &Path,
        output: &Path,
        mut progress: impl FnMut(f64),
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
        let cancelled = Arc::new(AtomicBool::new(false));
        {
            let mut active = self.active.lock().unwrap();
            if active.len() >= 2 {
                return Err("이미 두 파일을 인코딩하고 있습니다.".into());
            }
            if active.iter().any(|j| j.output == output)
                || output.try_exists().map_err(save_error)?
            {
                return Err(EXISTS.into());
            }
            active.push(Job {
                output: output.into(),
                cancelled: cancelled.clone(),
            });
        }

        // Contain failures in a codec so other files in a batch can finish.
        let result = catch_unwind(AssertUnwindSafe(|| {
            progress(0.0);
            let mut temp = tempfile::Builder::new()
                .prefix(".simple-encoder-")
                .suffix(".mp4")
                .tempfile_in(output.parent().unwrap())
                .map_err(save_error)?;
            transcode::convert(input, temp.as_file_mut(), &cancelled, progress).map_err(|err| {
                if !cancelled.load(Ordering::Acquire) {
                    log_event(format!("conversion failed {err:#}"));
                }
                if let Some(io) = err.downcast_ref::<io::Error>() {
                    format!("파일을 읽거나 저장할 수 없습니다. {io}")
                } else {
                    "인코딩할 수 없습니다. 원본의 코덱과 손상 여부를 확인해 주세요.".to_owned()
                }
            })?;
            Ok::<_, String>(temp)
        }))
        .unwrap_or_else(|_| {
            log_event("codec panic");
            Err("동영상 처리 중 오류가 발생했습니다.".into())
        });

        // Serialize cancellation with publishing. Never replace an existing file.
        let mut active = self.active.lock().unwrap();
        active.retain(|job| !Arc::ptr_eq(&job.cancelled, &cancelled));
        if cancelled.load(Ordering::Acquire) {
            return Ok(Outcome::Cancelled);
        }
        result?
            .persist_noclobber(output)
            .map_err(|err| save_error(err.error))?;
        Ok(Outcome::Completed)
    }
}
