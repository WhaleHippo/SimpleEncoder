#![cfg_attr(windows, windows_subsystem = "windows")]

mod encoder;
#[cfg(test)]
mod encoding_tests;
mod media;

use encoder::{Encoder, Outcome, Tools};
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex, OnceLock,
    },
    time::{Instant, SystemTime},
};
use tauri::{ipc::Channel, Manager, Window, WindowEvent};

static LOG: OnceLock<Mutex<File>> = OnceLock::new();

fn log_event(message: impl std::fmt::Display) {
    let seconds = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let line = format!("[{seconds}] {message}");
    eprintln!("{line}");
    if let Some(file) = LOG.get() {
        if let Ok(mut file) = file.lock() {
            let _ = writeln!(file, "{line}");
        }
    }
}

fn open_log(dir: PathBuf) -> std::io::Result<()> {
    fs::create_dir_all(&dir)?;
    let path = dir.join("encoder.log");
    if fs::metadata(&path).is_ok_and(|m| m.len() >= 1_048_576) {
        fs::rename(&path, dir.join("encoder.previous.log"))?;
    }
    let file = OpenOptions::new().create(true).append(true).open(path)?;
    let _ = LOG.set(Mutex::new(file));
    Ok(())
}

#[derive(Default)]
struct Worker {
    encoder: Encoder,
    closing: AtomicBool,
    inspecting: AtomicBool,
}

impl Worker {
    fn is_busy(&self) -> bool {
        self.inspecting.load(Ordering::SeqCst) || self.encoder.is_busy()
    }
}

#[derive(serde::Serialize)]
struct Selection {
    info: media::MediaInfo,
    thumbnail: Option<String>,
    output: PathBuf,
}

fn path_key(path: &Path) -> String {
    let key = path.to_string_lossy();
    if cfg!(windows) {
        key.replace('/', "\\").to_lowercase()
    } else {
        key.into_owned()
    }
}

#[tauri::command]
fn suggest_outputs(
    inputs: Vec<PathBuf>,
    directory: Option<PathBuf>,
    reserved: Option<Vec<PathBuf>>,
) -> Result<Vec<PathBuf>, String> {
    use std::collections::HashSet;
    let mut used: HashSet<_> = reserved
        .unwrap_or_default()
        .iter()
        .map(|p| path_key(p))
        .collect();
    inputs
        .iter()
        .map(|input| {
            let stem = input
                .file_stem()
                .ok_or("파일 이름을 확인해 주세요.")?
                .to_string_lossy();
            let dir = directory
                .as_deref()
                .or(input.parent())
                .filter(|p| p.is_absolute())
                .ok_or("저장 경로를 확인해 주세요.")?;
            for index in 1..=10000 {
                let suffix = if index == 1 {
                    String::new()
                } else {
                    format!("_{index}")
                };
                let path = dir.join(format!("{stem}_encoded{suffix}.mp4"));
                if used.insert(path_key(&path)) && !path.exists() {
                    return Ok(path);
                }
            }
            Err("사용할 수 있는 출력 파일 이름이 없습니다.".into())
        })
        .collect()
}

fn inspect_video(input: &Path, cancelled: impl Fn() -> bool) -> Result<Selection, String> {
    if !input.is_absolute() {
        return Err("동영상 경로를 확인해 주세요.".into());
    }
    let tools = Tools::discover();
    let info = media::probe(&tools.ffprobe, input, &cancelled)?;
    let thumbnail = tools.thumbnail(input, &info, cancelled);
    let output = suggest_outputs(vec![input.to_owned()], None, None)?.remove(0);
    log_event(format!("input {info:?}, thumbnail={}", thumbnail.is_some()));
    Ok(Selection {
        info,
        thumbnail,
        output,
    })
}

#[tauri::command]
async fn check_tools() -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(|| {
        let result = Tools::discover().check();
        if let Err(message) = &result {
            log_event(message);
        }
        result
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn inspect(window: Window, input: PathBuf) -> Result<Selection, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let worker = window.state::<Worker>();
        worker.inspecting.store(true, Ordering::SeqCst);
        let result = inspect_video(&input, || worker.closing.load(Ordering::SeqCst));
        worker.inspecting.store(false, Ordering::SeqCst);
        if worker.closing.load(Ordering::SeqCst) && !worker.is_busy() {
            let _ = window.destroy();
        }
        if let Err(error) = &result {
            log_event(format!("inspect failed {error}"));
        }
        result
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn encode(
    window: Window,
    input: PathBuf,
    output: PathBuf,
    progress: Channel<f64>,
) -> Result<Outcome, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let worker = window.state::<Worker>();
        let start = Instant::now();
        log_event("encode start");
        let result = worker
            .encoder
            .encode(&Tools::discover(), &input, &output, |seconds| {
                if worker.closing.load(Ordering::SeqCst) {
                    let _ = worker.encoder.cancel();
                } else {
                    let _ = progress.send(seconds);
                }
            });
        log_event(format!(
            "encode {result:?}, elapsed={:.2?}",
            start.elapsed()
        ));
        if worker.closing.load(Ordering::SeqCst) && !worker.is_busy() {
            let _ = window.destroy();
        }
        result
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
fn cancel(worker: tauri::State<'_, Worker>) -> Result<(), String> {
    log_event("cancel requested");
    worker.encoder.cancel()
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(Worker::default())
        .setup(|app| {
            if let Ok(path) = app.path().app_log_dir() {
                if let Err(error) = open_log(path) {
                    eprintln!("로그 파일 열기 실패. {error}");
                }
            }
            log_event(format!(
                "Simple Encoder {} ({})",
                env!("CARGO_PKG_VERSION"),
                std::env::consts::OS
            ));
            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                let worker = window.state::<Worker>();
                worker.closing.store(true, Ordering::SeqCst);
                if worker.is_busy() {
                    api.prevent_close();
                    log_event("cancelling before exit");
                    if let Err(e) = worker.encoder.cancel() {
                        log_event(e);
                    }
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            check_tools,
            inspect,
            suggest_outputs,
            encode,
            cancel
        ])
        .run(tauri::generate_context!())
        .expect("Simple Encoder 실행 실패");
}
