pub mod engine;
pub mod planner;
pub mod probe;
pub mod sidecar;

use engine::{
    analyze_file, repair_single_file, AnalysisResult, ProgressUpdate, RepairOptions, RepairOutcome,
};
use sidecar::{inspect_runtime, resolve_sidecars, RuntimeStatus};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tauri::{AppHandle, Emitter, Manager, State};

#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;

const VIDEO_EXTENSIONS: &[&str] = &["mp4", "mov", "mkv", "webm", "m4v"];
const ALLOWED_EXTERNAL_URLS: &[&str] = &[
    "https://www.tapxflow.com/",
    "https://www.tapxflow.com",
    "https://tapxflow.com/",
    "https://tapxflow.com",
];

pub struct BatchState {
    pub cancel_flag: Arc<AtomicBool>,
    pub running: Arc<AtomicBool>,
}

impl Default for BatchState {
    fn default() -> Self {
        Self {
            cancel_flag: Arc::new(AtomicBool::new(false)),
            running: Arc::new(AtomicBool::new(false)),
        }
    }
}

struct RunningGuard(Arc<AtomicBool>);

impl Drop for RunningGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

fn resource_dir_of(app: &AppHandle) -> Option<PathBuf> {
    app.path().resource_dir().ok()
}

fn is_video_file(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|s| s.to_str()) else {
        return false;
    };
    VIDEO_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str())
}

fn is_generated_output(path: &Path) -> bool {
    if let Some(parent_name) = path
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|s| s.to_str())
    {
        if parent_name.eq_ignore_ascii_case("repaired") {
            return true;
        }
    }
    if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
        if stem.ends_with("_repaired")
            || stem.ends_with("_48fps")
            || stem.contains("_repaired_")
            || stem.contains("_48fps_")
        {
            return true;
        }
    }
    false
}

fn collect_videos_recursive(path: &Path, out: &mut BTreeSet<PathBuf>, depth: usize) {
    if depth > 4 {
        return;
    }
    if path.is_file() {
        if is_video_file(path) {
            out.insert(path.to_path_buf());
        }
        return;
    }
    if path.is_dir() {
        if let Some(name) = path.file_name().and_then(|s| s.to_str()) {
            if name.eq_ignore_ascii_case("repaired") || name.starts_with('.') {
                return;
            }
        }
        if let Ok(entries) = std::fs::read_dir(path) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_file() && is_video_file(&p) && !is_generated_output(&p) {
                    out.insert(p);
                } else if p.is_dir() {
                    collect_videos_recursive(&p, out, depth + 1);
                }
            }
        }
    }
}

fn cancelled_outcome(path: String) -> RepairOutcome {
    RepairOutcome {
        input_path: path,
        output_path: String::new(),
        status: "cancelled".to_string(),
        mode: "none".to_string(),
        replaced_frames: 0,
        total_frames: 0,
        before_eff_fps: 0.0,
        after_eff_fps: 0.0,
        before_stall_pct: 0.0,
        after_stall_pct: 0.0,
        output_fps: String::new(),
        output_size_bytes: 0,
        elapsed_seconds: 0.0,
        message: "任务已取消".to_string(),
    }
}

#[tauri::command]
fn check_runtime(app: AppHandle) -> RuntimeStatus {
    inspect_runtime(resource_dir_of(&app).as_deref())
}

#[tauri::command]
fn expand_paths(paths: Vec<String>) -> Vec<String> {
    let mut found = BTreeSet::new();
    for raw in paths {
        let p = PathBuf::from(raw.trim());
        collect_videos_recursive(&p, &mut found, 0);
    }
    found
        .into_iter()
        .map(|p| p.display().to_string())
        .collect()
}

#[tauri::command]
async fn analyze_video_file(app: AppHandle, path: String) -> Result<AnalysisResult, String> {
    let res_dir = resource_dir_of(&app);
    tauri::async_runtime::spawn_blocking(move || {
        let sidecars = resolve_sidecars(res_dir.as_deref()).map_err(|s| s.message)?;
        let (_, _, summary) = analyze_file(&sidecars, Path::new(&path))?;
        Ok(summary)
    })
    .await
    .map_err(|e| format!("分析线程异常: {e}"))?
}

#[tauri::command]
async fn run_batch_repair(
    app: AppHandle,
    state: State<'_, BatchState>,
    paths: Vec<String>,
    options: RepairOptions,
) -> Result<Vec<RepairOutcome>, String> {
    if state
        .running
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err("已有批量任务正在运行，请等待完成或先取消".to_string());
    }
    let running_guard = RunningGuard(Arc::clone(&state.running));
    let cancel = Arc::clone(&state.cancel_flag);
    cancel.store(false, Ordering::Relaxed);
    let res_dir = resource_dir_of(&app);

    tauri::async_runtime::spawn_blocking(move || {
        let _guard = running_guard;
        let sidecars = resolve_sidecars(res_dir.as_deref()).map_err(|s| s.message)?;
        let mut outcomes = Vec::with_capacity(paths.len());
        for raw_path in paths {
            if cancel.load(Ordering::Relaxed) {
                let outcome = cancelled_outcome(raw_path);
                let _ = app.emit("repair-file-finished", &outcome);
                outcomes.push(outcome);
                continue;
            }
            let app_ref = app.clone();
            let outcome = repair_single_file(
                &sidecars,
                Path::new(&raw_path),
                &options,
                &cancel,
                |update: ProgressUpdate| {
                    let _ = app_ref.emit("repair-progress", update);
                },
            );
            let _ = app.emit("repair-file-finished", &outcome);
            outcomes.push(outcome);
        }
        Ok(outcomes)
    })
    .await
    .map_err(|e| format!("批处理任务异常: {e}"))?
}

#[tauri::command]
fn cancel_batch(state: State<'_, BatchState>) {
    state.cancel_flag.store(true, Ordering::Relaxed);
}

#[tauri::command]
fn open_in_file_manager(path: String) -> Result<(), String> {
    let target = dunce::simplified(Path::new(path.trim())).to_path_buf();
    let folder = if target.is_file() {
        target
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| target.clone())
    } else {
        target.clone()
    };
    if !folder.exists() {
        return Err("目标目录不存在".to_string());
    }

    #[cfg(target_os = "macos")]
    {
        let mut cmd = std::process::Command::new("open");
        if target.is_file() {
            cmd.arg("-R").arg(&target);
        } else {
            cmd.arg(&folder);
        }
        cmd.spawn().map_err(|e| format!("打开 Finder 失败: {e}"))?;
    }
    #[cfg(target_os = "windows")]
    {
        let mut cmd = std::process::Command::new("explorer.exe");
        if target.is_file() {
            // Quote only the path after `/select,` so paths with spaces/commas select accurately.
            let clean = dunce::simplified(&target);
            let quoted = clean.display().to_string().replace('"', "");
            cmd.raw_arg(format!("/select,\"{quoted}\""));
        } else {
            cmd.arg(dunce::simplified(&folder));
        }
        cmd.spawn()
            .map_err(|e| format!("打开资源管理器失败: {e}"))?;
    }
    #[cfg(target_os = "linux")]
    {
        std::process::Command::new("xdg-open")
            .arg(&folder)
            .spawn()
            .map_err(|e| format!("打开文件管理器失败: {e}"))?;
    }
    Ok(())
}

#[tauri::command]
fn open_external_url(url: String) -> Result<(), String> {
    let trimmed = url.trim();
    if !ALLOWED_EXTERNAL_URLS.contains(&trimmed) {
        return Err("仅允许打开已授权的官方平台链接".to_string());
    }
    open::that_detached(trimmed).map_err(|e| format!("打开浏览器失败: {e}"))
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(BatchState::default())
        .invoke_handler(tauri::generate_handler![
            check_runtime,
            expand_paths,
            analyze_video_file,
            run_batch_repair,
            cancel_batch,
            open_in_file_manager,
            open_external_url
        ])
        .run(tauri::generate_context!())
        .expect("error while running FrameFixer");
}
