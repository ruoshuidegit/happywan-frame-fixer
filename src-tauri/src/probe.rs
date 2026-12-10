use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::Path;
use std::process::{ChildStderr, Command, Stdio};
use std::thread::{self, JoinHandle};

#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[allow(unused_mut)]
pub fn make_command<S: AsRef<std::ffi::OsStr>>(program: S) -> Command {
    let mut cmd = Command::new(program);
    #[cfg(target_os = "windows")]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Drain a piped child stderr stream concurrently on a background thread so children
/// can never deadlock on OS pipe buffers (4 KB on Windows, 64 KB on macOS).
pub fn spawn_stderr_drain(stderr: Option<ChildStderr>) -> JoinHandle<String> {
    thread::spawn(move || {
        const MAX_KEEP: usize = 64 * 1024;
        let Some(mut pipe) = stderr else {
            return String::new();
        };
        let mut kept: Vec<u8> = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if kept.len() + n <= MAX_KEEP {
                        kept.extend_from_slice(&chunk[..n]);
                    } else if n >= MAX_KEEP {
                        kept.clear();
                        kept.extend_from_slice(&chunk[n - MAX_KEEP..n]);
                    } else {
                        let drop_n = kept.len() + n - MAX_KEEP;
                        kept.drain(..drop_n);
                        kept.extend_from_slice(&chunk[..n]);
                    }
                }
            }
        }
        String::from_utf8_lossy(&kept).trim().to_string()
    })
}

pub fn join_stderr(handle: JoinHandle<String>) -> String {
    handle.join().unwrap_or_default()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VideoMetadata {
    pub width: u32,
    pub height: u32,
    pub r_frame_rate: String,
    pub avg_frame_rate: String,
    pub fps: f64,
    pub duration: f64,
    pub has_audio: bool,
    pub audio_codec: Option<String>,
    pub color_space: Option<String>,
    pub color_primaries: Option<String>,
    pub color_transfer: Option<String>,
    pub color_range: Option<String>,
    pub bit_rate_mbps: Option<f64>,
    pub file_size_bytes: u64,
}

const STANDARD_FRAME_RATES: &[(&str, f64)] = &[
    ("24/1", 24.0),
    ("24000/1001", 24000.0 / 1001.0),
    ("25/1", 25.0),
    ("30/1", 30.0),
    ("30000/1001", 30000.0 / 1001.0),
    ("60/1", 60.0),
];

/// Parse ffprobe rational frame rate; returns `None` for `"0/0"`, invalid, or non-positive values.
pub fn parse_rate(rate_str: &str) -> Option<f64> {
    let text = rate_str.trim();
    if text.is_empty() || text == "0/0" {
        return None;
    }
    if let Some((num, den)) = text.split_once('/') {
        let n: f64 = num.trim().parse().ok()?;
        let d: f64 = den.trim().parse().ok()?;
        if d > 0.0 && n > 0.0 && n.is_finite() && d.is_finite() {
            return Some(n / d);
        }
        return None;
    }
    let v: f64 = text.parse().ok()?;
    if v > 0.0 && v.is_finite() {
        Some(v)
    } else {
        None
    }
}

/// Snap quantized VFR streams (e.g. HappyWan 24fps on 60Hz tick grid -> 24.02 avg) back to clean CFR,
/// and never emit invalid `"0/0"` to ffmpeg `-r`.
pub fn resolve_output_frame_rate(meta: &VideoMetadata) -> String {
    let avg_ok = parse_rate(&meta.avg_frame_rate).is_some();
    let r_ok = parse_rate(&meta.r_frame_rate).is_some();

    if avg_ok && meta.r_frame_rate == meta.avg_frame_rate {
        return meta.avg_frame_rate.clone();
    }
    let mut best_str = None;
    let mut best_diff = f64::MAX;
    for &(label, val) in STANDARD_FRAME_RATES {
        let diff = (meta.fps - val).abs();
        if diff < best_diff {
            best_diff = diff;
            best_str = Some(label);
        }
    }
    if best_diff <= 0.12 {
        if let Some(label) = best_str {
            return label.to_string();
        }
    }
    if avg_ok {
        meta.avg_frame_rate.clone()
    } else if r_ok {
        meta.r_frame_rate.clone()
    } else {
        "24/1".to_string()
    }
}

pub fn doubled_frame_rate(rate_str: &str) -> String {
    let trimmed = rate_str.trim();
    if let Some((num, den)) = trimmed.split_once('/') {
        if let (Ok(n), Ok(d)) = (num.parse::<u64>(), den.parse::<u64>()) {
            if n > 0 && d > 0 {
                return format!("{}/{}", n * 2, d);
            }
        }
    }
    let v = parse_rate(trimmed).unwrap_or(24.0);
    format!("{}/1", (v * 2.0).round().max(1.0) as u64)
}

/// Return MP4-safe audio encoder flags: stream-copy MP4-native codecs, transcode PCM/Vorbis/FLAC to AAC.
pub fn build_audio_ffmpeg_args(meta: &VideoMetadata) -> Vec<String> {
    if !meta.has_audio {
        return vec!["-an".to_string()];
    }
    let codec = meta
        .audio_codec
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if matches!(
        codec.as_str(),
        "aac" | "mp3" | "ac3" | "eac3" | "alac" | "opus"
    ) {
        vec!["-c:a".to_string(), "copy".to_string()]
    } else {
        vec![
            "-c:a".to_string(),
            "aac".to_string(),
            "-b:a".to_string(),
            "192k".to_string(),
        ]
    }
}

pub fn clean_color_tag(val: Option<&str>) -> Option<String> {
    let text = val?.trim().to_ascii_lowercase();
    if text.is_empty() || matches!(text.as_str(), "unknown" | "unspecified" | "reserved") {
        None
    } else {
        Some(text)
    }
}

fn valid_color_matrix(cs: &str) -> bool {
    matches!(cs, "bt709" | "bt470bg" | "smpte170m" | "bt2020nc")
}

fn default_primaries_for_matrix(matrix: &str) -> Option<&'static str> {
    match matrix {
        "bt709" => Some("bt709"),
        "bt470bg" => Some("bt470bg"),
        "smpte170m" => Some("smpte170m"),
        "bt2020nc" => Some("bt2020"),
        _ => None,
    }
}

fn default_transfer_for_matrix(matrix: &str) -> Option<&'static str> {
    match matrix {
        "bt709" => Some("bt709"),
        "bt470bg" => Some("gamma28"),
        "smpte170m" => Some("smpte170m"),
        "bt2020nc" => Some("bt2020-10"),
        _ => None,
    }
}

fn range_to_scale(cr: &str) -> Option<&'static str> {
    match cr {
        "tv" | "mpeg" | "limited" => Some("tv"),
        "pc" | "jpeg" | "full" => Some("full"),
        _ => None,
    }
}

fn range_to_mux(cr: &str) -> Option<&'static str> {
    match cr {
        "tv" | "mpeg" | "limited" => Some("tv"),
        "pc" | "jpeg" | "full" => Some("pc"),
        _ => None,
    }
}

/// Return (decode_extra_args, encode_extra_args) to preserve source YUV matrix & valid FFmpeg VUI tags.
pub fn build_color_ffmpeg_args(meta: &VideoMetadata) -> (Vec<String>, Vec<String>) {
    let cs = clean_color_tag(meta.color_space.as_deref());
    let cr = clean_color_tag(meta.color_range.as_deref());
    let cp = clean_color_tag(meta.color_primaries.as_deref());
    let ct = clean_color_tag(meta.color_transfer.as_deref());

    let matrix = cs.filter(|s| valid_color_matrix(s));
    let scale_range = cr.as_deref().and_then(range_to_scale);
    let mux_range = cr.as_deref().and_then(range_to_mux);

    let mut dec_opts: Vec<String> = Vec::new();
    let mut enc_opts: Vec<String> = Vec::new();
    if let Some(m) = &matrix {
        dec_opts.push(format!("in_color_matrix={m}"));
        enc_opts.push(format!("out_color_matrix={m}"));
    }
    if let Some(sr) = scale_range {
        dec_opts.push(format!("in_range={sr}"));
        enc_opts.push(format!("out_range={sr}"));
    }

    let mut dec_args: Vec<String> = Vec::new();
    let mut enc_args: Vec<String> = Vec::new();
    if !dec_opts.is_empty() {
        dec_opts.push("flags=accurate_rnd+full_chroma_int".to_string());
        dec_args.push("-vf".to_string());
        dec_args.push(format!("scale={}", dec_opts.join(":")));
    }
    if !enc_opts.is_empty() {
        enc_opts.push("flags=accurate_rnd+full_chroma_int".to_string());
        enc_args.push("-vf".to_string());
        enc_args.push(format!("scale={}", enc_opts.join(":")));
    }

    if let Some(m) = &matrix {
        enc_args.push("-colorspace".to_string());
        enc_args.push(m.clone());
        if let Some(p) = cp
            .as_deref()
            .or_else(|| default_primaries_for_matrix(m))
        {
            enc_args.push("-color_primaries".to_string());
            enc_args.push(p.to_string());
        }
        if let Some(t) = ct
            .as_deref()
            .or_else(|| default_transfer_for_matrix(m))
        {
            enc_args.push("-color_trc".to_string());
            enc_args.push(t.to_string());
        }
    } else {
        if let Some(p) = cp {
            enc_args.push("-color_primaries".to_string());
            enc_args.push(p);
        }
        if let Some(t) = ct {
            enc_args.push("-color_trc".to_string());
            enc_args.push(t);
        }
    }

    if let Some(mr) = mux_range {
        enc_args.push("-color_range".to_string());
        enc_args.push(mr.to_string());
    }

    (dec_args, enc_args)
}

#[derive(Deserialize)]
struct FfprobeOutput {
    streams: Option<Vec<FfprobeStream>>,
    format: Option<FfprobeFormat>,
}

#[derive(Deserialize)]
struct FfprobeStream {
    codec_type: Option<String>,
    codec_name: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    r_frame_rate: Option<String>,
    avg_frame_rate: Option<String>,
    duration: Option<String>,
    bit_rate: Option<String>,
    color_space: Option<String>,
    color_primaries: Option<String>,
    color_transfer: Option<String>,
    color_range: Option<String>,
}

#[derive(Deserialize)]
struct FfprobeFormat {
    duration: Option<String>,
    bit_rate: Option<String>,
}

pub fn probe_video(ffprobe_bin: &Path, video_path: &Path) -> Result<VideoMetadata, String> {
    let output = make_command(ffprobe_bin)
        .args([
            "-v",
            "error",
            "-show_entries",
            "stream=codec_type,codec_name,width,height,r_frame_rate,avg_frame_rate,duration,bit_rate,color_space,color_primaries,color_transfer,color_range",
            "-show_entries",
            "format=duration,bit_rate",
            "-of",
            "json",
        ])
        .arg(video_path)
        .output()
        .map_err(|e| format!("无法执行 ffprobe: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("ffprobe 解析失败: {}", stderr.trim()));
    }

    let parsed: FfprobeOutput =
        serde_json::from_slice(&output.stdout).map_err(|e| format!("ffprobe JSON 解析失败: {e}"))?;
    let streams = parsed.streams.unwrap_or_default();
    let v_stream = streams
        .iter()
        .find(|s| s.codec_type.as_deref() == Some("video"))
        .ok_or_else(|| "文件中未找到视频流".to_string())?;
    let a_stream = streams
        .iter()
        .find(|s| s.codec_type.as_deref() == Some("audio"));
    let has_audio = a_stream.is_some();
    let audio_codec = a_stream
        .and_then(|s| s.codec_name.as_deref())
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());

    let r_rate = v_stream
        .r_frame_rate
        .clone()
        .unwrap_or_else(|| "24/1".to_string());
    let avg_rate = v_stream
        .avg_frame_rate
        .clone()
        .unwrap_or_else(|| r_rate.clone());
    let fps = parse_rate(&avg_rate)
        .or_else(|| parse_rate(&r_rate))
        .unwrap_or(24.0);

    let dur_str = v_stream
        .duration
        .as_deref()
        .or_else(|| parsed.format.as_ref().and_then(|f| f.duration.as_deref()))
        .unwrap_or("0");
    let duration: f64 = dur_str.parse().unwrap_or(0.0);

    let br_str = v_stream
        .bit_rate
        .as_deref()
        .or_else(|| parsed.format.as_ref().and_then(|f| f.bit_rate.as_deref()));
    let bit_rate_mbps = br_str
        .and_then(|s| s.parse::<f64>().ok())
        .map(|bps| (bps / 1_000_000.0 * 100.0).round() / 100.0);

    let file_size_bytes = std::fs::metadata(video_path).map(|m| m.len()).unwrap_or(0);

    Ok(VideoMetadata {
        width: v_stream.width.ok_or("缺少视频宽度")?,
        height: v_stream.height.ok_or("缺少视频高度")?,
        r_frame_rate: r_rate,
        avg_frame_rate: avg_rate,
        fps,
        duration,
        has_audio,
        audio_codec,
        color_space: clean_color_tag(v_stream.color_space.as_deref()),
        color_primaries: clean_color_tag(v_stream.color_primaries.as_deref()),
        color_transfer: clean_color_tag(v_stream.color_transfer.as_deref()),
        color_range: clean_color_tag(v_stream.color_range.as_deref()),
        bit_rate_mbps,
        file_size_bytes,
    })
}

/// Decode downscaled 160x90 grayscale frames using `-fps_mode passthrough` so VFR streams
/// (like HappyWan 60Hz VFR 24fps) are read at their true stored frame count without CFR duplication.
pub fn extract_frame_diffs(ffmpeg_bin: &Path, video_path: &Path) -> Result<(usize, Vec<f32>), String> {
    const PROBE_W: usize = 160;
    const PROBE_H: usize = 90;
    const FRAME_BYTES: usize = PROBE_W * PROBE_H;

    let mut child = make_command(ffmpeg_bin)
        .args(["-v", "error", "-i"])
        .arg(video_path)
        .args([
            "-fps_mode",
            "passthrough",
            "-vf",
            "scale=160:90",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "gray",
            "-",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("无法启动 ffmpeg 抽帧分析: {e}"))?;

    let stderr_handle = spawn_stderr_drain(child.stderr.take());
    let mut stdout = child.stdout.take().ok_or("ffmpeg stdout 不可用")?;
    let mut prev: Vec<u8> = Vec::new();
    let mut curr = vec![0u8; FRAME_BYTES];
    let mut diffs: Vec<f32> = Vec::new();
    let mut n_frames: usize = 0;

    let read_res: Result<(), String> = (|| {
        loop {
            let mut filled = 0;
            while filled < FRAME_BYTES {
                match stdout.read(&mut curr[filled..]) {
                    Ok(0) => break,
                    Ok(n) => filled += n,
                    Err(e) => return Err(format!("读取 ffmpeg 帧数据失败: {e}")),
                }
            }
            if filled < FRAME_BYTES {
                break;
            }
            if !prev.is_empty() {
                let mut acc: u64 = 0;
                for (&a, &b) in prev.iter().zip(curr.iter()) {
                    acc += a.abs_diff(b) as u64;
                }
                diffs.push((acc as f64 / FRAME_BYTES as f64) as f32);
            } else {
                prev.resize(FRAME_BYTES, 0);
            }
            prev.copy_from_slice(&curr);
            n_frames += 1;
        }
        Ok(())
    })();

    drop(stdout);
    if read_res.is_err() {
        let _ = child.kill();
    }
    let status = child
        .wait()
        .map_err(|e| format!("等待 ffmpeg 结束失败: {e}"))?;
    let stderr = join_stderr(stderr_handle);
    read_res?;
    if !status.success() {
        return Err(format!("ffmpeg 解码分析失败: {stderr}"));
    }

    Ok((n_frames, diffs))
}
