use crate::probe::make_command;
use serde::Serialize;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct SidecarPaths {
    pub rife_bin: PathBuf,
    pub rife_model_dir: PathBuf,
    pub ffmpeg_bin: PathBuf,
    pub ffprobe_bin: PathBuf,
}

#[derive(Debug, Clone, Serialize)]
pub struct RuntimeStatus {
    pub ready: bool,
    pub gpu_devices: Vec<String>,
    pub rife_found: bool,
    pub model_found: bool,
    pub ffmpeg_found: bool,
    pub ffprobe_found: bool,
    pub message: String,
}

fn exe_name(base: &str) -> String {
    #[cfg(target_os = "windows")]
    {
        format!("{base}.exe")
    }
    #[cfg(not(target_os = "windows"))]
    {
        base.to_string()
    }
}

/// Strip Windows `\\?\` verbatim UNC prefixes returned by Tauri `resource_dir()` / `canonicalize()`
/// because native tools like `rife-ncnn-vulkan.exe` append `/flownet.param` with forward slashes
/// which Win32 `_wfopen` rejects on `\\?\` paths.
fn clean_native_path(path: PathBuf) -> PathBuf {
    dunce::simplified(&path).to_path_buf()
}

fn candidate_resource_roots(resource_dir: Option<&Path>) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(dir) = resource_dir {
        let base = clean_native_path(dir.to_path_buf());
        roots.push(base.clone());
        roots.push(base.join("resources"));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            let p = clean_native_path(parent.to_path_buf());
            roots.push(p.clone());
            roots.push(p.join("resources"));
            // macOS .app/Contents/MacOS -> ../Resources
            if let Some(contents) = p.parent() {
                roots.push(contents.join("Resources"));
                roots.push(contents.join("Resources").join("resources"));
            }
        }
    }
    // Dev checkout fallback: src-tauri/resources
    let manifest_res = clean_native_path(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("resources"));
    roots.push(manifest_res);
    roots
}

fn find_in_path(binary_name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(binary_name);
        if candidate.is_file() {
            return Some(clean_native_path(candidate));
        }
    }
    #[cfg(target_os = "macos")]
    {
        for extra in ["/opt/homebrew/bin", "/usr/local/bin"] {
            let candidate = Path::new(extra).join(binary_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn resolve_binary(roots: &[PathBuf], base_name: &str) -> Option<PathBuf> {
    let name = exe_name(base_name);
    for root in roots {
        let direct = root.join("bin").join(&name);
        if direct.is_file() {
            return Some(clean_native_path(direct));
        }
        let flat = root.join(&name);
        if flat.is_file() {
            return Some(clean_native_path(flat));
        }
    }
    find_in_path(&name)
}

fn resolve_model_dir(roots: &[PathBuf]) -> Option<PathBuf> {
    for root in roots {
        for rel in [
            Path::new("models").join("rife-v4.25"),
            Path::new("rife-v4.25").to_path_buf(),
        ] {
            let candidate = root.join(rel);
            if candidate.join("flownet.param").is_file() && candidate.join("flownet.bin").is_file() {
                return Some(clean_native_path(candidate));
            }
        }
    }
    None
}

pub fn resolve_sidecars(resource_dir: Option<&Path>) -> Result<SidecarPaths, RuntimeStatus> {
    let roots = candidate_resource_roots(resource_dir);
    let rife_bin = resolve_binary(&roots, "rife-ncnn-vulkan");
    let rife_model_dir = resolve_model_dir(&roots);
    let ffmpeg_bin = resolve_binary(&roots, "ffmpeg");
    let ffprobe_bin = resolve_binary(&roots, "ffprobe");

    if let (Some(r), Some(m), Some(ff), Some(fp)) =
        (rife_bin.clone(), rife_model_dir.clone(), ffmpeg_bin.clone(), ffprobe_bin.clone())
    {
        return Ok(SidecarPaths {
            rife_bin: r,
            rife_model_dir: m,
            ffmpeg_bin: ff,
            ffprobe_bin: fp,
        });
    }

    let mut missing = Vec::new();
    if rife_bin.is_none() {
        missing.push("rife-ncnn-vulkan");
    }
    if rife_model_dir.is_none() {
        missing.push("models/rife-v4.25");
    }
    if ffmpeg_bin.is_none() {
        missing.push("ffmpeg");
    }
    if ffprobe_bin.is_none() {
        missing.push("ffprobe");
    }

    Err(RuntimeStatus {
        ready: false,
        gpu_devices: Vec::new(),
        rife_found: rife_bin.is_some(),
        model_found: rife_model_dir.is_some(),
        ffmpeg_found: ffmpeg_bin.is_some(),
        ffprobe_found: ffprobe_bin.is_some(),
        message: format!("缺少运行组件: {}", missing.join(", ")),
    })
}

pub fn inspect_runtime(resource_dir: Option<&Path>) -> RuntimeStatus {
    match resolve_sidecars(resource_dir) {
        Ok(paths) => {
            let gpu_devices = detect_gpus(&paths.rife_bin);
            let msg = if gpu_devices.is_empty() {
                "RIFE v4.25 就绪 (自动选择 GPU/CPU)".to_string()
            } else {
                format!("RIFE v4.25 就绪 · {}", gpu_devices[0])
            };
            RuntimeStatus {
                ready: true,
                gpu_devices,
                rife_found: true,
                model_found: true,
                ffmpeg_found: true,
                ffprobe_found: true,
                message: msg,
            }
        }
        Err(status) => status,
    }
}

fn detect_gpus(rife_bin: &Path) -> Vec<String> {
    let out = make_command(rife_bin).arg("-l").output();
    let Ok(output) = out else {
        return Vec::new();
    };
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    combined
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with('[') && line.contains(']'))
        .map(ToString::to_string)
        .collect()
}
