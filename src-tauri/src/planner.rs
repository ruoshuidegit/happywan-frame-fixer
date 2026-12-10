use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SlotSpec {
    pub left_idx: usize,
    pub right_idx: usize,
    pub timestep: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepairPlan {
    /// "none" | "slot_replace" | "cadence_16_to_24"
    pub mode: String,
    pub total_frames: usize,
    pub active_edges: usize,
    pub stalled_edges: usize,
    pub stall_ratio: f64,
    pub effective_fps_before: f64,
    pub mod4_medians: [f64; 4],
    pub mod3_medians: [f64; 3],
    pub mod4_stall_rates: [f64; 4],
    pub mod3_stall_rates: [f64; 3],
    pub scene_cuts: Vec<usize>,
    pub replacements: BTreeMap<usize, SlotSpec>,
}

fn median_f32(slice: &[f32]) -> f32 {
    if slice.is_empty() {
        return 0.0;
    }
    let mut buf = slice.to_vec();
    buf.sort_by(|a, b| a.total_cmp(b));
    let mid = buf.len() / 2;
    if buf.len() % 2 == 1 {
        buf[mid]
    } else {
        0.5 * (buf[mid - 1] + buf[mid])
    }
}

fn round_dec(v: f64, digits: i32) -> f64 {
    let factor = 10_f64.powi(digits);
    (v * factor).round() / factor
}

pub fn build_repair_plan(
    n_frames: usize,
    diffs: &[f32],
    fps: f64,
    min_trigger_stall_ratio: f64,
) -> RepairPlan {
    const ACTIVE_MOTION_THRESH: f32 = 0.75;
    const DUP_REL_THRESH: f32 = 0.28;
    const DUP_MAX_ABS: f32 = 1.5;
    const SCENE_CUT_ABS: f32 = 36.0;
    const SCENE_CUT_MIN: f32 = 16.0;
    const SCENE_CUT_REL: f32 = 3.8;

    let n_edges = diffs.len();
    if n_frames < 5 || n_edges < 4 {
        return RepairPlan {
            mode: "none".to_string(),
            total_frames: n_frames,
            active_edges: 0,
            stalled_edges: 0,
            stall_ratio: 0.0,
            effective_fps_before: round_dec(fps, 2),
            mod4_medians: [1.0; 4],
            mod3_medians: [1.0; 3],
            mod4_stall_rates: [0.0; 4],
            mod3_stall_rates: [0.0; 3],
            scene_cuts: Vec::new(),
            replacements: BTreeMap::new(),
        };
    }

    let mut local_med = vec![0.0_f32; n_edges];
    for (i, slot) in local_med.iter_mut().enumerate() {
        let lo = i.saturating_sub(4);
        let hi = (i + 5).min(n_edges);
        *slot = median_f32(&diffs[lo..hi]);
    }

    let mut active = vec![false; n_edges];
    let mut is_cut = vec![false; n_edges];
    let mut is_dup = vec![false; n_edges];
    let mut rel: Vec<Option<f32>> = vec![None; n_edges];
    let mut scene_cuts = Vec::new();
    let mut active_count: usize = 0;
    let mut stalled_count: usize = 0;

    for i in 0..n_edges {
        let med = local_med[i];
        let safe_med = med.max(1e-6);
        let d = diffs[i];
        let act = med >= ACTIVE_MOTION_THRESH;
        let cut = d >= SCENE_CUT_ABS || (d >= SCENE_CUT_MIN && d >= SCENE_CUT_REL * safe_med);
        let dup = act && !cut && d <= DUP_REL_THRESH * safe_med && d <= DUP_MAX_ABS;

        active[i] = act;
        is_cut[i] = cut;
        is_dup[i] = dup;
        if act {
            rel[i] = Some(d / safe_med);
            active_count += 1;
        }
        if cut {
            scene_cuts.push(i);
        }
        if dup {
            stalled_count += 1;
        }
    }

    let stall_ratio = if active_count > 0 {
        stalled_count as f64 / active_count as f64
    } else {
        0.0
    };
    let effective_fps_before = round_dec(fps * (1.0 - stall_ratio), 2);

    let phase_stats = |period: usize| -> (Vec<f64>, Vec<f64>) {
        let mut meds = Vec::with_capacity(period);
        let mut rates = Vec::with_capacity(period);
        for k in 0..period {
            let mut vals: Vec<f32> = Vec::new();
            let mut act_n = 0usize;
            let mut dup_n = 0usize;
            let mut idx = k;
            while idx < n_edges {
                if let Some(v) = rel[idx] {
                    vals.push(v);
                }
                if active[idx] {
                    act_n += 1;
                    if is_dup[idx] {
                        dup_n += 1;
                    }
                }
                idx += period;
            }
            meds.push(if vals.is_empty() {
                1.0
            } else {
                round_dec(median_f32(&vals) as f64, 2)
            });
            rates.push(if act_n > 0 {
                round_dec(dup_n as f64 / act_n as f64, 3)
            } else {
                0.0
            });
        }
        (meds, rates)
    };

    let (m4_med_v, m4_rate_v) = phase_stats(4);
    let (m3_med_v, m3_rate_v) = phase_stats(3);
    let mod4_medians = [m4_med_v[0], m4_med_v[1], m4_med_v[2], m4_med_v[3]];
    let mod3_medians = [m3_med_v[0], m3_med_v[1], m3_med_v[2]];
    let mod4_stall_rates = [m4_rate_v[0], m4_rate_v[1], m4_rate_v[2], m4_rate_v[3]];
    let mod3_stall_rates = [m3_rate_v[0], m3_rate_v[1], m3_rate_v[2]];

    if stall_ratio < min_trigger_stall_ratio {
        return RepairPlan {
            mode: "none".to_string(),
            total_frames: n_frames,
            active_edges: active_count,
            stalled_edges: stalled_count,
            stall_ratio: round_dec(stall_ratio, 4),
            effective_fps_before,
            mod4_medians,
            mod3_medians,
            mod4_stall_rates,
            mod3_stall_rates,
            scene_cuts,
            replacements: BTreeMap::new(),
        };
    }

    let max_p3 = mod3_stall_rates.iter().copied().fold(0.0_f64, f64::max);
    let max_p4 = mod4_stall_rates.iter().copied().fold(0.0_f64, f64::max);
    let use_16_to_24 = max_p3 >= 0.55 && max_p3 > max_p4 + 0.15;

    let mut replacements: BTreeMap<usize, SlotSpec> = BTreeMap::new();
    let mode: String = if use_16_to_24 {
        let mut dup_phase = 0usize;
        for k in 1..3 {
            if mod3_stall_rates[k] > mod3_stall_rates[dup_phase] {
                dup_phase = k;
            }
        }
        let mut i = dup_phase;
        while i + 4 < n_frames {
            if is_dup[i]
                && !is_cut[i]
                && !is_cut[i + 1]
                && !is_cut[i + 2]
                && !is_cut[i + 3]
                && (active[i + 1] || active[i + 2])
            {
                replacements.insert(
                    i + 2,
                    SlotSpec {
                        left_idx: i + 1,
                        right_idx: i + 2,
                        timestep: 2.0 / 3.0,
                    },
                );
                replacements.insert(
                    i + 3,
                    SlotSpec {
                        left_idx: i + 2,
                        right_idx: i + 4,
                        timestep: 1.0 / 3.0,
                    },
                );
            }
            i += 3;
        }
        if replacements.is_empty() {
            "none".to_string()
        } else {
            "cadence_16_to_24".to_string()
        }
    } else {
        let mut idx = 0usize;
        while idx < n_edges {
            if !is_dup[idx] {
                idx += 1;
                continue;
            }
            let mut run_end = idx;
            while run_end + 1 < n_edges && is_dup[run_end + 1] {
                run_end += 1;
            }
            let run_len = run_end - idx + 1;
            let safe_med = local_med[idx].max(1e-6);

            if run_len == 1 {
                let has_left = idx >= 1 && !is_cut[idx - 1];
                let has_right = idx + 2 < n_frames && !is_cut[idx + 1];
                if has_left && has_right {
                    let left_jump = diffs[idx - 1];
                    let right_jump = diffs[idx + 1];
                    if left_jump >= right_jump {
                        if left_jump >= 0.65 * safe_med {
                            replacements.insert(
                                idx,
                                SlotSpec {
                                    left_idx: idx - 1,
                                    right_idx: idx + 1,
                                    timestep: 0.5,
                                },
                            );
                        }
                    } else if right_jump >= 0.65 * safe_med {
                        replacements.insert(
                            idx + 1,
                            SlotSpec {
                                left_idx: idx,
                                right_idx: idx + 2,
                                timestep: 0.5,
                            },
                        );
                    }
                }
            } else if run_len == 2 {
                let has_left = idx >= 1 && !is_cut[idx - 1];
                let has_right = idx + 3 < n_frames && !is_cut[idx + 2];
                if has_left && has_right {
                    let left_jump = diffs[idx - 1];
                    let right_jump = diffs[idx + 2];
                    if left_jump >= right_jump {
                        replacements.insert(
                            idx,
                            SlotSpec {
                                left_idx: idx - 1,
                                right_idx: idx + 2,
                                timestep: 1.0 / 3.0,
                            },
                        );
                        replacements.insert(
                            idx + 1,
                            SlotSpec {
                                left_idx: idx - 1,
                                right_idx: idx + 2,
                                timestep: 2.0 / 3.0,
                            },
                        );
                    } else {
                        replacements.insert(
                            idx + 1,
                            SlotSpec {
                                left_idx: idx,
                                right_idx: idx + 3,
                                timestep: 1.0 / 3.0,
                            },
                        );
                        replacements.insert(
                            idx + 2,
                            SlotSpec {
                                left_idx: idx,
                                right_idx: idx + 3,
                                timestep: 2.0 / 3.0,
                            },
                        );
                    }
                }
            }
            idx = run_end + 1;
        }
        if replacements.is_empty() {
            "none".to_string()
        } else {
            "slot_replace".to_string()
        }
    };

    RepairPlan {
        mode,
        total_frames: n_frames,
        active_edges: active_count,
        stalled_edges: stalled_count,
        stall_ratio: round_dec(stall_ratio, 4),
        effective_fps_before,
        mod4_medians,
        mod3_medians,
        mod4_stall_rates,
        mod3_stall_rates,
        scene_cuts,
        replacements,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::probe::{
        build_audio_ffmpeg_args, build_color_ffmpeg_args, parse_rate, resolve_output_frame_rate,
        VideoMetadata,
    };

    fn sample_meta() -> VideoMetadata {
        VideoMetadata {
            width: 1280,
            height: 720,
            r_frame_rate: "60/1".to_string(),
            avg_frame_rate: "43260/1801".to_string(),
            fps: 43260.0 / 1801.0,
            duration: 30.017,
            has_audio: true,
            audio_codec: Some("aac".to_string()),
            color_space: Some("bt709".to_string()),
            color_primaries: None,
            color_transfer: None,
            color_range: Some("tv".to_string()),
            bit_rate_mbps: Some(12.5),
            file_size_bytes: 45_000_000,
        }
    }

    #[test]
    fn detects_happywan_2_0_1_1_cadence() {
        let mut diffs = Vec::new();
        for _ in 0..10 {
            diffs.extend_from_slice(&[20.0_f32, 0.02, 10.0, 10.0]);
        }
        let plan = build_repair_plan(diffs.len() + 1, &diffs, 24.0, 0.03);
        assert_eq!(plan.mode, "slot_replace");
        assert!((plan.stall_ratio - 0.25).abs() < 0.01);
        assert!((plan.effective_fps_before - 18.0).abs() < 0.2);
        assert_eq!(
            plan.replacements.get(&1),
            Some(&SlotSpec {
                left_idx: 0,
                right_idx: 2,
                timestep: 0.5
            })
        );
        assert_eq!(plan.replacements.len(), 10);
    }

    #[test]
    fn detects_symmetric_1_0_2_1_cadence() {
        let mut diffs = Vec::new();
        for _ in 0..10 {
            diffs.extend_from_slice(&[10.0_f32, 0.02, 20.0, 10.0]);
        }
        let plan = build_repair_plan(diffs.len() + 1, &diffs, 24.0, 0.03);
        assert_eq!(plan.mode, "slot_replace");
        assert_eq!(
            plan.replacements.get(&2),
            Some(&SlotSpec {
                left_idx: 1,
                right_idx: 3,
                timestep: 0.5
            })
        );
    }

    #[test]
    fn detects_extend_3_frame_16fps_cadence() {
        let mut diffs = Vec::new();
        for _ in 0..12 {
            diffs.extend_from_slice(&[0.05_f32, 5.0, 5.0]);
        }
        let plan = build_repair_plan(diffs.len() + 1, &diffs, 24.0, 0.03);
        assert_eq!(plan.mode, "cadence_16_to_24");
        assert!((plan.effective_fps_before - 16.0).abs() < 0.5);
        assert_eq!(
            plan.replacements.get(&2),
            Some(&SlotSpec {
                left_idx: 1,
                right_idx: 2,
                timestep: 2.0 / 3.0
            })
        );
        assert_eq!(
            plan.replacements.get(&3),
            Some(&SlotSpec {
                left_idx: 2,
                right_idx: 4,
                timestep: 1.0 / 3.0
            })
        );
    }

    #[test]
    fn skips_clean_24fps_and_scene_cuts() {
        let clean = vec![8.5_f32; 80];
        let plan = build_repair_plan(81, &clean, 24.0, 0.03);
        assert_eq!(plan.mode, "none");
        assert!(plan.replacements.is_empty());

        let mut with_cut = Vec::new();
        for _ in 0..8 {
            with_cut.extend_from_slice(&[15.0_f32, 0.02, 8.0, 8.0]);
        }
        with_cut[4] = 55.0;
        let cut_plan = build_repair_plan(with_cut.len() + 1, &with_cut, 24.0, 0.03);
        assert!(cut_plan.scene_cuts.contains(&4));
        assert!(!cut_plan.replacements.contains_key(&5));
        assert!(cut_plan.replacements.contains_key(&9));
    }

    #[test]
    fn snaps_60hz_vfr_handles_zero_rate_and_valid_color_audio_tags() {
        let meta = sample_meta();
        assert_eq!(resolve_output_frame_rate(&meta), "24/1");
        let (dec, enc) = build_color_ffmpeg_args(&meta);
        assert_eq!(
            dec,
            vec![
                "-vf",
                "scale=in_color_matrix=bt709:in_range=tv:flags=accurate_rnd+full_chroma_int"
            ]
        );
        assert!(enc.iter().any(|s| s == "bt709"));
        assert!(enc.iter().any(|s| s == "tv"));
        assert_eq!(build_audio_ffmpeg_args(&meta), vec!["-c:a", "copy"]);

        // 0/0 avg_frame_rate falls back cleanly to r_frame_rate, never emits "0/0".
        assert_eq!(parse_rate("0/0"), None);
        let mut mkv_meta = sample_meta();
        mkv_meta.avg_frame_rate = "0/0".to_string();
        mkv_meta.r_frame_rate = "30/1".to_string();
        mkv_meta.fps = 30.0;
        mkv_meta.audio_codec = Some("pcm_s16le".to_string());
        mkv_meta.color_space = Some("bt2020nc".to_string());
        assert_eq!(resolve_output_frame_rate(&mkv_meta), "30/1");
        assert_eq!(
            build_audio_ffmpeg_args(&mkv_meta),
            vec!["-c:a", "aac", "-b:a", "192k"]
        );
        let (_, enc2020) = build_color_ffmpeg_args(&mkv_meta);
        assert!(enc2020.windows(2).any(|w| w == ["-color_primaries", "bt2020"]));
        assert!(enc2020.windows(2).any(|w| w == ["-color_trc", "bt2020-10"]));
    }
}
