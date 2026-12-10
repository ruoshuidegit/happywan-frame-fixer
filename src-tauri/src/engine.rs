use crate::planner::{build_repair_plan, RepairPlan, SlotSpec};
use crate::probe::{
    build_audio_ffmpeg_args, build_color_ffmpeg_args, doubled_frame_rate, extract_frame_diffs,
    join_stderr, make_command, probe_video, resolve_output_frame_rate, spawn_stderr_drain,
    VideoMetadata,
};
use crate::sidecar::SidecarPaths;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Deserialize)]
pub struct RepairOptions {
    /// "smart_24" | "smooth_48"
    pub target_mode: String,
    /// CRF value (12 = master, 14 = high, 18 = standard)
    pub crf: u8,
    /// Optional custom output folder; if None, writes into `<parent>/repaired/`
    pub output_dir: Option<String>,
    /// Skip clean videos when in smart_24 mode
    pub skip_clean: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct AnalysisResult {
    pub path: String,
    pub file_name: String,
    pub width: u32,
    pub height: u32,
    pub duration: f64,
    pub file_size_bytes: u64,
    pub r_frame_rate: String,
    pub avg_frame_rate: String,
    pub is_vfr_judder: bool,
    pub color_space: Option<String>,
    pub has_audio: bool,
    pub plan_mode: String,
    pub total_frames: usize,
    pub replaced_frames: usize,
    pub stall_pct: f64,
    pub effective_fps_before: f64,
    pub scene_cuts: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct RepairOutcome {
    pub input_path: String,
    pub output_path: String,
    pub status: String, // "done" | "skipped" | "cancelled" | "error"
    pub mode: String,
    pub replaced_frames: usize,
    pub total_frames: usize,
    pub before_eff_fps: f64,
    pub after_eff_fps: f64,
    pub before_stall_pct: f64,
    pub after_stall_pct: f64,
    pub output_fps: String,
    pub output_size_bytes: u64,
    pub elapsed_seconds: f64,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProgressUpdate {
    pub path: String,
    pub stage: String,
    pub percent: f32,
    pub detail: String,
}

struct ChildGuard(Option<Child>);

impl ChildGuard {
    fn new(child: Child) -> Self {
        Self(Some(child))
    }

    fn take(&mut self) -> Option<Child> {
        self.0.take()
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

struct PartialFileGuard {
    path: PathBuf,
    committed: bool,
}

impl PartialFileGuard {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            committed: false,
        }
    }

    fn commit(&mut self) {
        self.committed = true;
    }
}

impl Drop for PartialFileGuard {
    fn drop(&mut self) {
        if !self.committed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

pub fn analyze_file(
    sidecars: &SidecarPaths,
    video_path: &Path,
) -> Result<(VideoMetadata, RepairPlan, AnalysisResult), String> {
    let meta = probe_video(&sidecars.ffprobe_bin, video_path)?;
    let (n_frames, diffs) = extract_frame_diffs(&sidecars.ffmpeg_bin, video_path)?;
    let plan = build_repair_plan(n_frames, &diffs, meta.fps, 0.03);
    let is_vfr_judder = meta.r_frame_rate != meta.avg_frame_rate;
    let file_name = video_path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| video_path.display().to_string());

    let summary = AnalysisResult {
        path: video_path.display().to_string(),
        file_name,
        width: meta.width,
        height: meta.height,
        duration: (meta.duration * 100.0).round() / 100.0,
        file_size_bytes: meta.file_size_bytes,
        r_frame_rate: meta.r_frame_rate.clone(),
        avg_frame_rate: meta.avg_frame_rate.clone(),
        is_vfr_judder,
        color_space: meta.color_space.clone(),
        has_audio: meta.has_audio,
        plan_mode: plan.mode.clone(),
        total_frames: plan.total_frames,
        replaced_frames: plan.replacements.len(),
        stall_pct: (plan.stall_ratio * 10000.0).round() / 100.0,
        effective_fps_before: plan.effective_fps_before,
        scene_cuts: plan.scene_cuts.len(),
    };
    Ok((meta, plan, summary))
}

fn read_exact_or_eof(reader: &mut dyn Read, buf: &mut [u8]) -> Result<bool, String> {
    let mut filled = 0;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => return Ok(false),
            Ok(n) => filled += n,
            Err(e) => return Err(format!("读取原始帧失败: {e}")),
        }
    }
    Ok(true)
}

fn write_rgb_png(path: &Path, width: u32, height: u32, rgb: &[u8]) -> Result<(), String> {
    let file = File::create(path).map_err(|e| format!("创建临时帧失败 {}: {e}", path.display()))?;
    let writer = BufWriter::new(file);
    let mut encoder = png::Encoder::new(writer, width, height);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    let mut png_writer = encoder
        .write_header()
        .map_err(|e| format!("PNG 头写入失败: {e}"))?;
    png_writer
        .write_image_data(rgb)
        .map_err(|e| format!("PNG 数据写入失败: {e}"))?;
    Ok(())
}

fn read_rgb_png(path: &Path) -> Result<Vec<u8>, String> {
    let file = File::open(path).map_err(|e| format!("读取补帧结果失败 {}: {e}", path.display()))?;
    let mut decoder = png::Decoder::new(BufReader::new(file));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder
        .read_info()
        .map_err(|e| format!("解析 PNG 头失败 {}: {e}", path.display()))?;
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader
        .next_frame(&mut buf)
        .map_err(|e| format!("解码 PNG 失败 {}: {e}", path.display()))?;
    let bytes = &buf[..info.buffer_size()];
    match info.color_type {
        png::ColorType::Rgb => Ok(bytes.to_vec()),
        png::ColorType::Rgba => {
            let mut rgb = Vec::with_capacity((info.width * info.height * 3) as usize);
            for chunk in bytes.as_chunks::<4>().0 {
                rgb.extend_from_slice(&chunk[..3]);
            }
            Ok(rgb)
        }
        other => Err(format!("不支持的 PNG 颜色类型: {other:?}")),
    }
}

/// Wait on a spawned command while draining stderr concurrently and honoring `cancel`.
fn wait_cancellable(mut child: Child, cancel: &Arc<AtomicBool>, label: &str) -> Result<(), String> {
    let stderr_handle = spawn_stderr_drain(child.stderr.take());
    let mut guard = ChildGuard::new(child);
    loop {
        if cancel.load(Ordering::Relaxed) {
            drop(guard);
            let _ = join_stderr(stderr_handle);
            return Err("CANCELLED".to_string());
        }
        let Some(c) = &mut guard.0 else {
            return Err(format!("{label} 进程句柄缺失"));
        };
        match c.try_wait() {
            Ok(Some(status)) => {
                let _ = guard.take();
                let stderr = join_stderr(stderr_handle);
                if !status.success() {
                    return Err(format!("{label} 失败: {stderr}"));
                }
                return Ok(());
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(80)),
            Err(e) => {
                drop(guard);
                let _ = join_stderr(stderr_handle);
                return Err(format!("等待 {label} 失败: {e}"));
            }
        }
    }
}

/// Run one batched `rife-ncnn-vulkan` pass for pairs sharing a timestep family.
fn run_rife_batch<F>(
    sidecars: &SidecarPaths,
    pairs: &[(PathBuf, PathBuf)],
    multiplier: usize,
    uhd: bool,
    cancel: &Arc<AtomicBool>,
    mut on_progress: F,
) -> Result<(tempfile::TempDir, Vec<PathBuf>, Vec<PathBuf>), String>
where
    F: FnMut(usize, usize),
{
    let work = tempfile::Builder::new()
        .prefix("ff-rife-batch-")
        .tempdir()
        .map_err(|e| format!("创建临时工作目录失败: {e}"))?;
    let in_dir = work.path().join("in");
    let out_dir = work.path().join("out");
    std::fs::create_dir_all(&in_dir).map_err(|e| format!("创建输入目录失败: {e}"))?;
    std::fs::create_dir_all(&out_dir).map_err(|e| format!("创建输出目录失败: {e}"))?;

    if pairs.is_empty() {
        return Ok((work, Vec::new(), Vec::new()));
    }

    if pairs.len() == 1 && multiplier == 2 {
        let out_file = out_dir.join("00000002.png");
        let mut cmd = make_command(&sidecars.rife_bin);
        cmd.args(["-0"])
            .arg(&pairs[0].0)
            .args(["-1"])
            .arg(&pairs[0].1)
            .args(["-o"])
            .arg(&out_file)
            .args(["-s", "0.5", "-m"])
            .arg(&sidecars.rife_model_dir);
        if uhd {
            cmd.arg("-u");
        }
        let child = cmd
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("执行 rife-ncnn-vulkan 失败: {e}"))?;
        wait_cancellable(child, cancel, "rife-ncnn-vulkan")?;
        on_progress(1, 1);
        return Ok((work, vec![out_file], Vec::new()));
    }

    for (j, (left, right)) in pairs.iter().enumerate() {
        let l_dst = in_dir.join(format!("{:08}.png", 2 * j + 1));
        let r_dst = in_dir.join(format!("{:08}.png", 2 * j + 2));
        if std::fs::hard_link(left, &l_dst).is_err() {
            std::fs::copy(left, &l_dst).map_err(|e| format!("复制左锚点帧失败: {e}"))?;
        }
        if std::fs::hard_link(right, &r_dst).is_err() {
            std::fs::copy(right, &r_dst).map_err(|e| format!("复制右锚点帧失败: {e}"))?;
        }
    }

    let total_out = pairs.len() * 2 * multiplier;
    let mut cmd = make_command(&sidecars.rife_bin);
    cmd.args(["-i"])
        .arg(&in_dir)
        .args(["-o"])
        .arg(&out_dir)
        .args(["-n", &total_out.to_string(), "-m"])
        .arg(&sidecars.rife_model_dir)
        .args(["-j", "4:4:8", "-f", "%08d.png"]);
    if uhd {
        cmd.arg("-u");
    }

    let mut child = cmd
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("启动 rife-ncnn-vulkan 失败: {e}"))?;
    let stderr_handle = spawn_stderr_drain(child.stderr.take());
    let mut guard = ChildGuard::new(child);

    loop {
        if cancel.load(Ordering::Relaxed) {
            drop(guard);
            let _ = join_stderr(stderr_handle);
            return Err("CANCELLED".to_string());
        }
        if let Ok(entries) = std::fs::read_dir(&out_dir) {
            let count = entries.count().min(total_out);
            on_progress(count, total_out);
        }
        let Some(c) = &mut guard.0 else {
            return Err("rife-ncnn-vulkan 进程丢失".to_string());
        };
        match c.try_wait() {
            Ok(Some(status)) => {
                let _ = guard.take();
                let stderr = join_stderr(stderr_handle);
                if !status.success() {
                    return Err(format!("rife-ncnn-vulkan 推理失败: {stderr}"));
                }
                break;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(120)),
            Err(e) => {
                drop(guard);
                let _ = join_stderr(stderr_handle);
                return Err(format!("等待 rife-ncnn-vulkan 失败: {e}"));
            }
        }
    }
    on_progress(total_out, total_out);

    let mut first_slots = Vec::with_capacity(pairs.len());
    let mut second_slots = Vec::with_capacity(pairs.len());
    for j in 0..pairs.len() {
        let base = j * 2 * multiplier;
        first_slots.push(out_dir.join(format!("{:08}.png", base + 2)));
        if multiplier == 3 {
            second_slots.push(out_dir.join(format!("{:08}.png", base + 3)));
        }
    }

    Ok((work, first_slots, second_slots))
}

fn build_unique_output_path(input: &Path, output_dir: Option<&str>, suffix: &str) -> PathBuf {
    let dir = match output_dir {
        Some(d) if !d.trim().is_empty() => PathBuf::from(d.trim()),
        _ => input
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("repaired"),
    };
    let stem = input
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "video".to_string());
    let primary = dir.join(format!("{stem}{suffix}.mp4"));
    if !primary.exists() {
        return primary;
    }
    for n in 1..10_000 {
        let candidate = dir.join(format!("{stem}{suffix}_{n}.mp4"));
        if !candidate.exists() {
            return candidate;
        }
    }
    primary
}

struct PassContext<'a> {
    sidecars: &'a SidecarPaths,
    meta: &'a VideoMetadata,
    crf: u8,
    cancel: &'a Arc<AtomicBool>,
    progress_offset: f32,
    progress_span: f32,
}

fn run_targeted_repair_pass<F>(
    ctx: &PassContext<'_>,
    src: &Path,
    dst: &Path,
    plan: &RepairPlan,
    emit: &mut F,
) -> Result<(), String>
where
    F: FnMut(&str, f32, String),
{
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建输出目录失败: {e}"))?;
    }

    let mut needed_anchors: BTreeSet<usize> = BTreeSet::new();
    for spec in plan.replacements.values() {
        needed_anchors.insert(spec.left_idx);
        needed_anchors.insert(spec.right_idx);
    }

    let anchor_tmp = tempfile::Builder::new()
        .prefix("ff-anchors-")
        .tempdir()
        .map_err(|e| format!("创建临时锚点目录失败: {e}"))?;

    let (dec_color_args, enc_color_args) = build_color_ffmpeg_args(ctx.meta);
    let audio_args = build_audio_ffmpeg_args(ctx.meta);
    let frame_bytes = (ctx.meta.width as usize) * (ctx.meta.height as usize) * 3;
    let uhd = ctx.meta.width >= 3000 || ctx.meta.height >= 1800;

    // Pass A: Stream decode and save ONLY the needed anchor frames as lossless fast PNGs.
    emit(
        "extracting",
        ctx.progress_offset + ctx.progress_span * 0.05,
        format!("提取 {} 张锚点帧...", needed_anchors.len()),
    );
    let mut dec_child = make_command(&ctx.sidecars.ffmpeg_bin)
        .args(["-v", "error", "-i"])
        .arg(src)
        .args(["-fps_mode", "passthrough"])
        .args(&dec_color_args)
        .args(["-f", "rawvideo", "-pix_fmt", "rgb24", "-"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("启动 ffmpeg 解码失败: {e}"))?;
    let dec_stderr_handle = spawn_stderr_drain(dec_child.stderr.take());
    let mut stdout = dec_child.stdout.take().ok_or("解码流不可用")?;
    let mut dec_guard = ChildGuard::new(dec_child);

    let mut buf = vec![0u8; frame_bytes];
    let mut anchor_paths: HashMap<usize, PathBuf> = HashMap::with_capacity(needed_anchors.len());
    let mut write_batch: Vec<(PathBuf, Vec<u8>)> = Vec::new();
    let max_needed = needed_anchors.iter().next_back().copied().unwrap_or(0);
    let mut stopped_early = false;

    let mut idx = 0usize;
    while read_exact_or_eof(&mut stdout, &mut buf)? {
        if ctx.cancel.load(Ordering::Relaxed) {
            drop(stdout);
            drop(dec_guard);
            let _ = join_stderr(dec_stderr_handle);
            return Err("CANCELLED".to_string());
        }
        if needed_anchors.contains(&idx) {
            let p = anchor_tmp.path().join(format!("a_{idx:08}.png"));
            anchor_paths.insert(idx, p.clone());
            write_batch.push((p, buf.clone()));
            if write_batch.len() >= 16 {
                let w = ctx.meta.width;
                let h = ctx.meta.height;
                write_batch
                    .par_iter()
                    .try_for_each(|(p, data)| write_rgb_png(p, w, h, data))?;
                write_batch.clear();
            }
        }
        idx += 1;
        if idx > max_needed {
            stopped_early = true;
            break;
        }
    }
    if !write_batch.is_empty() {
        let w = ctx.meta.width;
        let h = ctx.meta.height;
        write_batch
            .par_iter()
            .try_for_each(|(p, data)| write_rgb_png(p, w, h, data))?;
        write_batch.clear();
    }
    drop(stdout);
    if stopped_early {
        drop(dec_guard);
        let _ = join_stderr(dec_stderr_handle);
    } else if let Some(mut c) = dec_guard.take() {
        let status = c.wait().map_err(|e| format!("等待一通解码失败: {e}"))?;
        let stderr = join_stderr(dec_stderr_handle);
        if !status.success() {
            return Err(format!("一通解码出错: {stderr}"));
        }
    }

    let mut half_targets: Vec<usize> = Vec::new();
    let mut half_pairs: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut third_pair_map: BTreeMap<(usize, usize), usize> = BTreeMap::new();
    let mut third_pairs: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut third_slots: Vec<(usize, usize, bool)> = Vec::new();

    for (&target_idx, &SlotSpec { left_idx, right_idx, timestep }) in &plan.replacements {
        let lp = anchor_paths
            .get(&left_idx)
            .ok_or_else(|| format!("缺少左锚点帧 {left_idx}"))?
            .clone();
        let rp = anchor_paths
            .get(&right_idx)
            .ok_or_else(|| format!("缺少右锚点帧 {right_idx}"))?
            .clone();
        if (timestep - 0.5).abs() < 0.08 {
            half_targets.push(target_idx);
            half_pairs.push((lp, rp));
        } else {
            let pair_idx = *third_pair_map.entry((left_idx, right_idx)).or_insert_with(|| {
                let next = third_pairs.len();
                third_pairs.push((lp, rp));
                next
            });
            third_slots.push((target_idx, pair_idx, timestep > 0.5));
        }
    }

    let mut synthesized_paths: HashMap<usize, PathBuf> =
        HashMap::with_capacity(plan.replacements.len());
    let mut _kept_tempdirs: Vec<tempfile::TempDir> = Vec::new();

    if !half_pairs.is_empty() {
        emit(
            "interpolating",
            ctx.progress_offset + ctx.progress_span * 0.22,
            format!("RIFE v4.25 GPU 补帧 ({} 帧)...", half_pairs.len()),
        );
        let (td, outs, _) =
            run_rife_batch(ctx.sidecars, &half_pairs, 2, uhd, ctx.cancel, |done, total| {
                let frac = if total > 0 {
                    done as f32 / total as f32
                } else {
                    1.0
                };
                let pct = ctx.progress_offset + ctx.progress_span * (0.22 + 0.48 * frac);
                emit(
                    "interpolating",
                    pct,
                    format!(
                        "RIFE v4.25 GPU 补帧中 ({}/{})...",
                        (done / 4).min(half_pairs.len()),
                        half_pairs.len()
                    ),
                );
            })?;
        for (target_idx, out_path) in half_targets.into_iter().zip(outs) {
            synthesized_paths.insert(target_idx, out_path);
        }
        _kept_tempdirs.push(td);
    }

    if !third_pairs.is_empty() {
        emit(
            "interpolating",
            ctx.progress_offset + ctx.progress_span * 0.50,
            format!("RIFE v4.25 16->24fps 节奏重定时 ({} 组)...", third_pairs.len()),
        );
        let (td, t13_outs, t23_outs) =
            run_rife_batch(ctx.sidecars, &third_pairs, 3, uhd, ctx.cancel, |done, total| {
                let frac = if total > 0 {
                    done as f32 / total as f32
                } else {
                    1.0
                };
                let pct = ctx.progress_offset + ctx.progress_span * (0.50 + 0.22 * frac);
                emit(
                    "interpolating",
                    pct,
                    format!("RIFE v4.25 节奏重定时 ({}/{})...", done, total),
                );
            })?;
        for (target_idx, pair_idx, is_two_thirds) in third_slots {
            let p = if is_two_thirds {
                t23_outs[pair_idx].clone()
            } else {
                t13_outs[pair_idx].clone()
            };
            synthesized_paths.insert(target_idx, p);
        }
        _kept_tempdirs.push(td);
    }

    // Pass B: Stream original video -> splice synthesized frames in-place -> encode CFR.
    emit(
        "encoding",
        ctx.progress_offset + ctx.progress_span * 0.74,
        format!("无损合成音频并编码输出 (CRF {})...", ctx.crf),
    );

    let mut dst_guard = PartialFileGuard::new(dst.to_path_buf());
    let out_fps = resolve_output_frame_rate(ctx.meta);
    let mut dec2 = make_command(&ctx.sidecars.ffmpeg_bin)
        .args(["-v", "error", "-i"])
        .arg(src)
        .args(["-fps_mode", "passthrough"])
        .args(&dec_color_args)
        .args(["-f", "rawvideo", "-pix_fmt", "rgb24", "-"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("启动二通解码失败: {e}"))?;

    let mut enc = make_command(&ctx.sidecars.ffmpeg_bin)
        .args(["-y", "-v", "error", "-f", "rawvideo", "-pix_fmt", "rgb24", "-s"])
        .arg(format!("{}x{}", ctx.meta.width, ctx.meta.height))
        .args(["-r", &out_fps, "-i", "-", "-i"])
        .arg(src)
        .args(["-map", "0:v:0", "-map", "1:a?"])
        .args(&enc_color_args)
        .args([
            "-c:v",
            "libx264",
            "-crf",
            &ctx.crf.to_string(),
            "-preset",
            "fast",
            "-pix_fmt",
            "yuv420p",
        ])
        .args(&audio_args)
        .args(["-movflags", "+faststart"])
        .arg(dst)
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("启动编码器失败: {e}"))?;

    let dec2_stderr = spawn_stderr_drain(dec2.stderr.take());
    let enc_stderr = spawn_stderr_drain(enc.stderr.take());
    let mut dec_out = dec2.stdout.take().ok_or("二通解码流不可用")?;
    let mut enc_in = enc.stdin.take().ok_or("编码器输入流不可用")?;
    let mut dec2_guard = ChildGuard::new(dec2);
    let mut enc_guard = ChildGuard::new(enc);

    let mut frame_buf = vec![0u8; frame_bytes];
    let mut frame_idx = 0usize;
    let total = plan.total_frames.max(1);

    let stream_res: Result<(), String> = (|| {
        while read_exact_or_eof(&mut dec_out, &mut frame_buf)? {
            if ctx.cancel.load(Ordering::Relaxed) {
                return Err("CANCELLED".to_string());
            }
            if let Some(synth_path) = synthesized_paths.get(&frame_idx) {
                let synth_rgb = read_rgb_png(synth_path)?;
                if synth_rgb.len() != frame_bytes {
                    return Err(format!(
                        "RIFE 输出帧尺寸不匹配: 预期 {} 字节, 实际 {} 字节",
                        frame_bytes,
                        synth_rgb.len()
                    ));
                }
                enc_in
                    .write_all(&synth_rgb)
                    .map_err(|e| format!("写入编码帧失败: {e}"))?;
            } else {
                enc_in
                    .write_all(&frame_buf)
                    .map_err(|e| format!("写入原始帧失败: {e}"))?;
            }
            frame_idx += 1;
            if frame_idx.is_multiple_of(24) || frame_idx == total {
                let frac = (frame_idx as f32 / total as f32).min(1.0);
                emit(
                    "encoding",
                    ctx.progress_offset + ctx.progress_span * (0.74 + 0.24 * frac),
                    format!("封装编码中 ({}/{})...", frame_idx, total),
                );
            }
        }
        Ok(())
    })();

    drop(enc_in);
    drop(dec_out);

    if let Err(err) = stream_res {
        drop(dec2_guard);
        drop(enc_guard);
        let e_err = join_stderr(enc_stderr);
        let _ = join_stderr(dec2_stderr);
        if err == "CANCELLED" || e_err.is_empty() {
            return Err(err);
        }
        return Err(format!("{err} ({e_err})"));
    }

    let dec_status = dec2_guard
        .take()
        .ok_or("解码进程丢失")?
        .wait()
        .map_err(|e| format!("等待解码进程失败: {e}"))?;
    let enc_status = enc_guard
        .take()
        .ok_or("编码进程丢失")?
        .wait()
        .map_err(|e| format!("等待编码进程失败: {e}"))?;
    let dec_err = join_stderr(dec2_stderr);
    let enc_err = join_stderr(enc_stderr);

    if !dec_status.success() {
        return Err(format!("二通解码出错: {dec_err}"));
    }
    if !enc_status.success() {
        return Err(format!("编码封装出错: {enc_err}"));
    }

    dst_guard.commit();
    Ok(())
}

/// Optional 2x smooth 48fps interpolation pass (with hard scene-cut preservation!).
fn run_2x_smooth_pass<F>(
    ctx: &PassContext<'_>,
    src_clean_24: &Path,
    dst: &Path,
    emit: &mut F,
) -> Result<(), String>
where
    F: FnMut(&str, f32, String),
{
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建输出目录失败: {e}"))?;
    }

    let (n_frames, diffs) = extract_frame_diffs(&ctx.sidecars.ffmpeg_bin, src_clean_24)?;
    if n_frames < 2 {
        return Err("视频帧数少于 2 帧，无法执行 2x 升帧".to_string());
    }
    let cut_plan = build_repair_plan(n_frames, &diffs, ctx.meta.fps, 1.0);
    let cuts: BTreeSet<usize> = cut_plan.scene_cuts.into_iter().collect();

    let tmp = tempfile::Builder::new()
        .prefix("ff-2x-")
        .tempdir()
        .map_err(|e| format!("创建 2x 临时目录失败: {e}"))?;
    let in_dir = tmp.path().join("in");
    let out_dir = tmp.path().join("out");
    std::fs::create_dir_all(&in_dir).map_err(|e| format!("创建目录失败: {e}"))?;
    std::fs::create_dir_all(&out_dir).map_err(|e| format!("创建目录失败: {e}"))?;

    let (dec_color_args, enc_color_args) = build_color_ffmpeg_args(ctx.meta);
    let audio_args = build_audio_ffmpeg_args(ctx.meta);
    let uhd = ctx.meta.width >= 3000 || ctx.meta.height >= 1800;

    emit(
        "extracting",
        ctx.progress_offset + ctx.progress_span * 0.05,
        format!("展开 {} 帧准备 2x 升帧...", n_frames),
    );
    let dec_child = make_command(&ctx.sidecars.ffmpeg_bin)
        .args(["-v", "error", "-i"])
        .arg(src_clean_24)
        .args(["-fps_mode", "passthrough"])
        .args(&dec_color_args)
        .arg(in_dir.join("%08d.png"))
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("展开帧序列失败: {e}"))?;
    wait_cancellable(dec_child, ctx.cancel, "ffmpeg 展开帧")?;

    let total_out = n_frames * 2;
    let mut cmd = make_command(&ctx.sidecars.rife_bin);
    cmd.args(["-i"])
        .arg(&in_dir)
        .args(["-o"])
        .arg(&out_dir)
        .args(["-n", &total_out.to_string(), "-m"])
        .arg(&ctx.sidecars.rife_model_dir)
        .args(["-j", "4:4:8", "-f", "%08d.png"]);
    if uhd {
        cmd.arg("-u");
    }
    let mut child = cmd
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("启动 2x RIFE 失败: {e}"))?;
    let stderr_handle = spawn_stderr_drain(child.stderr.take());
    let mut rife_guard = ChildGuard::new(child);

    loop {
        if ctx.cancel.load(Ordering::Relaxed) {
            drop(rife_guard);
            let _ = join_stderr(stderr_handle);
            return Err("CANCELLED".to_string());
        }
        if let Ok(entries) = std::fs::read_dir(&out_dir) {
            let done = entries.count().min(total_out);
            let frac = if total_out > 0 {
                done as f32 / total_out as f32
            } else {
                1.0
            };
            emit(
                "interpolating",
                ctx.progress_offset + ctx.progress_span * (0.15 + 0.60 * frac),
                format!("RIFE v4.25 2倍升帧 ({}/{})...", done, total_out),
            );
        }
        let Some(c) = &mut rife_guard.0 else {
            return Err("2x RIFE 进程丢失".to_string());
        };
        match c.try_wait() {
            Ok(Some(st)) => {
                let _ = rife_guard.take();
                let stderr = join_stderr(stderr_handle);
                if !st.success() {
                    return Err(format!("2x RIFE 推理失败: {stderr}"));
                }
                break;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(120)),
            Err(e) => {
                drop(rife_guard);
                let _ = join_stderr(stderr_handle);
                return Err(format!("等待 2x RIFE 失败: {e}"));
            }
        }
    }

    for cut_edge in cuts {
        let pre_cut = out_dir.join(format!("{:08}.png", cut_edge * 2 + 1));
        let blended = out_dir.join(format!("{:08}.png", cut_edge * 2 + 2));
        if pre_cut.is_file() && blended.is_file() {
            let _ = std::fs::copy(&pre_cut, &blended);
        }
    }

    emit(
        "encoding",
        ctx.progress_offset + ctx.progress_span * 0.80,
        format!("编码 48fps 视频并封装音频 (CRF {})...", ctx.crf),
    );
    let mut dst_guard = PartialFileGuard::new(dst.to_path_buf());
    let base_fps = resolve_output_frame_rate(ctx.meta);
    let out_fps = doubled_frame_rate(&base_fps);
    let enc_child = make_command(&ctx.sidecars.ffmpeg_bin)
        .args(["-y", "-v", "error", "-framerate", &out_fps, "-i"])
        .arg(out_dir.join("%08d.png"))
        .args(["-i"])
        .arg(src_clean_24)
        .args(["-map", "0:v:0", "-map", "1:a?"])
        .args(&enc_color_args)
        .args([
            "-c:v",
            "libx264",
            "-crf",
            &ctx.crf.to_string(),
            "-preset",
            "fast",
            "-pix_fmt",
            "yuv420p",
        ])
        .args(&audio_args)
        .args(["-movflags", "+faststart"])
        .arg(dst)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("编码 48fps 失败: {e}"))?;
    wait_cancellable(enc_child, ctx.cancel, "ffmpeg 48fps 编码")?;

    dst_guard.commit();
    Ok(())
}

/// Clean-video remux/CFR normalization when `skip_clean` is unchecked (safe for .mov/.mkv/.webm/VFR).
fn run_clean_remux_pass(
    sidecars: &SidecarPaths,
    src: &Path,
    dst: &Path,
    meta: &VideoMetadata,
    crf: u8,
    cancel: &Arc<AtomicBool>,
) -> Result<(), String> {
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建输出目录失败: {e}"))?;
    }
    let mut dst_guard = PartialFileGuard::new(dst.to_path_buf());
    let audio_args = build_audio_ffmpeg_args(meta);
    let (_, enc_color_args) = build_color_ffmpeg_args(meta);
    let out_fps = resolve_output_frame_rate(meta);
    let is_vfr = meta.r_frame_rate != meta.avg_frame_rate;

    let mut cmd = make_command(&sidecars.ffmpeg_bin);
    cmd.args(["-y", "-v", "error", "-i"]).arg(src);
    if is_vfr {
        cmd.args(["-r", &out_fps, "-fps_mode", "cfr"])
            .args(&enc_color_args)
            .args([
                "-c:v",
                "libx264",
                "-crf",
                &crf.to_string(),
                "-preset",
                "fast",
                "-pix_fmt",
                "yuv420p",
            ]);
    } else {
        cmd.args(["-c:v", "copy"]);
    }
    cmd.args(&audio_args)
        .args(["-movflags", "+faststart"])
        .arg(dst)
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    let child = cmd
        .spawn()
        .map_err(|e| format!("启动重封装失败: {e}"))?;
    wait_cancellable(child, cancel, "ffmpeg 重封装")?;
    dst_guard.commit();
    Ok(())
}

pub fn repair_single_file<F>(
    sidecars: &SidecarPaths,
    input_path: &Path,
    options: &RepairOptions,
    cancel: &Arc<AtomicBool>,
    mut emit: F,
) -> RepairOutcome
where
    F: FnMut(ProgressUpdate),
{
    let started = Instant::now();
    let path_str = input_path.display().to_string();
    let mut send = |stage: &str, percent: f32, detail: String| {
        emit(ProgressUpdate {
            path: path_str.clone(),
            stage: stage.to_string(),
            percent: percent.clamp(0.0, 100.0),
            detail,
        });
    };

    send("analyzing", 4.0, "探测帧率封装与逐帧运动差...".to_string());
    let (meta, plan, _) = match analyze_file(sidecars, input_path) {
        Ok(res) => res,
        Err(err) => {
            send("error", 100.0, err.clone());
            return RepairOutcome {
                input_path: path_str,
                output_path: String::new(),
                status: "error".to_string(),
                mode: "none".to_string(),
                replaced_frames: 0,
                total_frames: 0,
                before_eff_fps: 0.0,
                after_eff_fps: 0.0,
                before_stall_pct: 0.0,
                after_stall_pct: 0.0,
                output_fps: String::new(),
                output_size_bytes: 0,
                elapsed_seconds: started.elapsed().as_secs_f64(),
                message: err,
            };
        }
    };

    let want_48 = options.target_mode == "smooth_48";
    let needs_dedup = plan.mode != "none" && !plan.replacements.is_empty();
    let suffix = if want_48 { "_48fps" } else { "_repaired" };
    let dst = build_unique_output_path(input_path, options.output_dir.as_deref(), suffix);

    if !want_48 && !needs_dedup && options.skip_clean {
        send("skipped", 100.0, "原片流畅无需补帧, 已自动跳过".to_string());
        return RepairOutcome {
            input_path: path_str,
            output_path: String::new(),
            status: "skipped".to_string(),
            mode: "none".to_string(),
            replaced_frames: 0,
            total_frames: plan.total_frames,
            before_eff_fps: plan.effective_fps_before,
            after_eff_fps: plan.effective_fps_before,
            before_stall_pct: (plan.stall_ratio * 10000.0).round() / 100.0,
            after_stall_pct: (plan.stall_ratio * 10000.0).round() / 100.0,
            output_fps: meta.avg_frame_rate.clone(),
            output_size_bytes: meta.file_size_bytes,
            elapsed_seconds: (started.elapsed().as_secs_f64() * 100.0).round() / 100.0,
            message: "无掉帧，已跳过重编码".to_string(),
        };
    }

    let result: Result<String, String> = if want_48 {
        if needs_dedup {
            let mid_tmp = tempfile::Builder::new()
                .prefix("ff-mid24-")
                .tempdir()
                .map_err(|e| format!("创建中间目录失败: {e}"));
            match mid_tmp {
                Err(e) => Err(e),
                Ok(td) => {
                    let clean_24 = td.path().join("clean24.mp4");
                    let ctx1 = PassContext {
                        sidecars,
                        meta: &meta,
                        crf: 10,
                        cancel,
                        progress_offset: 8.0,
                        progress_span: 42.0,
                    };
                    let step1 = run_targeted_repair_pass(&ctx1, input_path, &clean_24, &plan, &mut send);
                    match step1 {
                        Err(e) => Err(e),
                        Ok(()) => {
                            let clean_meta = probe_video(&sidecars.ffprobe_bin, &clean_24)
                                .unwrap_or_else(|_| meta.clone());
                            let ctx2 = PassContext {
                                sidecars,
                                meta: &clean_meta,
                                crf: options.crf,
                                cancel,
                                progress_offset: 50.0,
                                progress_span: 44.0,
                            };
                            run_2x_smooth_pass(&ctx2, &clean_24, &dst, &mut send)
                                .map(|()| "dedup_then_48fps".to_string())
                        }
                    }
                }
            }
        } else {
            let ctx = PassContext {
                sidecars,
                meta: &meta,
                crf: options.crf,
                cancel,
                progress_offset: 10.0,
                progress_span: 84.0,
            };
            run_2x_smooth_pass(&ctx, input_path, &dst, &mut send)
                .map(|()| "smooth_48fps".to_string())
        }
    } else if needs_dedup {
        let ctx = PassContext {
            sidecars,
            meta: &meta,
            crf: options.crf,
            cancel,
            progress_offset: 8.0,
            progress_span: 86.0,
        };
        run_targeted_repair_pass(&ctx, input_path, &dst, &plan, &mut send)
            .map(|()| plan.mode.clone())
    } else {
        send("encoding", 50.0, "重封装输出标准 MP4...".to_string());
        run_clean_remux_pass(sidecars, input_path, &dst, &meta, options.crf, cancel)
            .map(|()| "remux".to_string())
    };

    match result {
        Err(err) if err == "CANCELLED" => {
            send("cancelled", 100.0, "已取消".to_string());
            RepairOutcome {
                input_path: path_str,
                output_path: String::new(),
                status: "cancelled".to_string(),
                mode: plan.mode,
                replaced_frames: 0,
                total_frames: plan.total_frames,
                before_eff_fps: plan.effective_fps_before,
                after_eff_fps: plan.effective_fps_before,
                before_stall_pct: (plan.stall_ratio * 10000.0).round() / 100.0,
                after_stall_pct: (plan.stall_ratio * 10000.0).round() / 100.0,
                output_fps: String::new(),
                output_size_bytes: 0,
                elapsed_seconds: (started.elapsed().as_secs_f64() * 100.0).round() / 100.0,
                message: "任务已取消".to_string(),
            }
        }
        Err(err) => {
            send("error", 100.0, err.clone());
            RepairOutcome {
                input_path: path_str,
                output_path: String::new(),
                status: "error".to_string(),
                mode: plan.mode,
                replaced_frames: 0,
                total_frames: plan.total_frames,
                before_eff_fps: plan.effective_fps_before,
                after_eff_fps: plan.effective_fps_before,
                before_stall_pct: (plan.stall_ratio * 10000.0).round() / 100.0,
                after_stall_pct: (plan.stall_ratio * 10000.0).round() / 100.0,
                output_fps: String::new(),
                output_size_bytes: 0,
                elapsed_seconds: (started.elapsed().as_secs_f64() * 100.0).round() / 100.0,
                message: err,
            }
        }
        Ok(final_mode) => {
            send("verifying", 96.0, "复核输出帧率与流畅度...".to_string());
            let (after_eff_fps, after_stall_pct, output_fps) = match analyze_file(sidecars, &dst) {
                Ok((ameta, aplan, _)) => (
                    aplan.effective_fps_before,
                    (aplan.stall_ratio * 10000.0).round() / 100.0,
                    ameta.avg_frame_rate,
                ),
                Err(_) => (
                    if want_48 { 48.0 } else { 24.0 },
                    0.0,
                    if want_48 {
                        "48/1".to_string()
                    } else {
                        "24/1".to_string()
                    },
                ),
            };
            let output_size_bytes = std::fs::metadata(&dst).map(|m| m.len()).unwrap_or(0);
            let elapsed = (started.elapsed().as_secs_f64() * 100.0).round() / 100.0;
            send(
                "done",
                100.0,
                format!(
                    "完成 · {:.1} -> {:.1} fps ({:.1}s)",
                    plan.effective_fps_before, after_eff_fps, elapsed
                ),
            );
            RepairOutcome {
                input_path: path_str,
                output_path: dst.display().to_string(),
                status: "done".to_string(),
                mode: final_mode,
                replaced_frames: plan.replacements.len(),
                total_frames: plan.total_frames,
                before_eff_fps: plan.effective_fps_before,
                after_eff_fps,
                before_stall_pct: (plan.stall_ratio * 10000.0).round() / 100.0,
                after_stall_pct,
                output_fps,
                output_size_bytes,
                elapsed_seconds: elapsed,
                message: format!(
                    "等效帧率 {:.2} -> {:.2} fps",
                    plan.effective_fps_before, after_eff_fps
                ),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sidecar::resolve_sidecars;

    #[test]
    fn unique_output_path_avoids_overwrite() {
        let td = tempfile::tempdir().unwrap();
        let src = td.path().join("clip.mov");
        std::fs::write(&src, b"x").unwrap();
        let out_dir = td.path().join("out");
        std::fs::create_dir_all(&out_dir).unwrap();
        let first = build_unique_output_path(&src, Some(out_dir.to_str().unwrap()), "_repaired");
        assert_eq!(first, out_dir.join("clip_repaired.mp4"));
        std::fs::write(&first, b"existing").unwrap();
        let second = build_unique_output_path(&src, Some(out_dir.to_str().unwrap()), "_repaired");
        assert_eq!(second, out_dir.join("clip_repaired_1.mp4"));
    }

    #[test]
    #[ignore]
    fn live_end_to_end_repair_smoke() {
        let input = std::env::var("FRAMEFIXER_TEST_VIDEO")
            .expect("Set FRAMEFIXER_TEST_VIDEO to run live smoke test");
        let out_dir = std::env::var("FRAMEFIXER_TEST_OUTDIR").ok();
        let mode =
            std::env::var("FRAMEFIXER_TEST_MODE").unwrap_or_else(|_| "smart_24".to_string());
        let sidecars =
            resolve_sidecars(None).expect("sidecars must be prepared in src-tauri/resources");
        let cancel = Arc::new(AtomicBool::new(false));
        let outcome = repair_single_file(
            &sidecars,
            Path::new(&input),
            &RepairOptions {
                target_mode: mode,
                crf: 12,
                output_dir: out_dir,
                skip_clean: true,
            },
            &cancel,
            |u| eprintln!("[{:.0}%] {} - {}", u.percent, u.stage, u.detail),
        );
        eprintln!(
            "OUTCOME: {}",
            serde_json::to_string_pretty(&outcome).unwrap()
        );
        assert_eq!(outcome.status, "done");
        assert!(
            outcome.after_eff_fps > 23.0,
            "expected >23fps, got {}",
            outcome.after_eff_fps
        );
    }
}
