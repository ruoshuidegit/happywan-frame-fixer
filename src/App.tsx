import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { invoke, isTauri } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { open } from "@tauri-apps/plugin-dialog";

interface RuntimeStatus {
  ready: boolean;
  gpu_devices: string[];
  rife_found: boolean;
  model_found: boolean;
  ffmpeg_found: boolean;
  ffprobe_found: boolean;
  message: string;
}

interface AnalysisResult {
  path: string;
  file_name: string;
  width: number;
  height: number;
  duration: number;
  file_size_bytes: number;
  r_frame_rate: string;
  avg_frame_rate: string;
  is_vfr_judder: boolean;
  color_space: string | null;
  has_audio: boolean;
  plan_mode: string;
  total_frames: number;
  replaced_frames: number;
  stall_pct: number;
  effective_fps_before: number;
  scene_cuts: number;
}

interface RepairOutcome {
  input_path: string;
  output_path: string;
  status: "done" | "skipped" | "cancelled" | "error";
  mode: string;
  replaced_frames: number;
  total_frames: number;
  before_eff_fps: number;
  after_eff_fps: number;
  before_stall_pct: number;
  after_stall_pct: number;
  output_fps: string;
  output_size_bytes: number;
  elapsed_seconds: number;
  message: string;
}

interface ProgressUpdate {
  path: string;
  stage: string;
  percent: number;
  detail: string;
}

type QueueStatus = "analyzing" | "ready" | "processing" | "done" | "skipped" | "cancelled" | "error";

interface QueueItem {
  path: string;
  fileName: string;
  status: QueueStatus;
  percent: number;
  detail: string;
  analysis?: AnalysisResult;
  outcome?: RepairOutcome;
}

const PLATFORM_URL = "https://www.tapxflow.com/";

const QUALITY_PRESETS = [
  { id: "master", label: "母带档", crf: 12, hint: "CRF 12" },
  { id: "high", label: "高画质", crf: 14, hint: "CRF 14" },
  { id: "standard", label: "标准档", crf: 18, hint: "CRF 18" },
] as const;

function formatMB(bytes: number): string {
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

function baseName(p: string): string {
  const parts = p.split(/[\\/]/);
  return parts[parts.length - 1] || p;
}

function planLabel(mode: string): string {
  if (mode === "slot_replace") return "4帧掉帧修补";
  if (mode === "cadence_16_to_24") return "16->24fps 节奏重构";
  return "画面流畅";
}

export default function App() {
  const [runtime, setRuntime] = useState<RuntimeStatus | null>(null);
  const [items, setItems] = useState<QueueItem[]>([]);
  const [targetMode, setTargetMode] = useState<"smart_24" | "smooth_48">("smart_24");
  const [crf, setCrf] = useState<number>(12);
  const [skipClean, setSkipClean] = useState<boolean>(true);
  const [outputDir, setOutputDir] = useState<string>("");
  const [isRunning, setIsRunning] = useState<boolean>(false);
  const [isDragging, setIsDragging] = useState<boolean>(false);

  // Track queued paths synchronously in a ref so React 19 async state batching
  // and StrictMode double-invocations never drop analysis jobs.
  const knownPathsRef = useRef<Set<string>>(new Set());
  const isRunningRef = useRef<boolean>(false);

  useEffect(() => {
    isRunningRef.current = isRunning;
  }, [isRunning]);

  useEffect(() => {
    if (!isTauri()) {
      setRuntime({
        ready: false,
        gpu_devices: [],
        rife_found: false,
        model_found: false,
        ffmpeg_found: false,
        ffprobe_found: false,
        message: "浏览器预览模式（请在桌面客户端中运行）",
      });
      return;
    }
    invoke<RuntimeStatus>("check_runtime")
      .then(setRuntime)
      .catch((err) => {
        setRuntime({
          ready: false,
          gpu_devices: [],
          rife_found: false,
          model_found: false,
          ffmpeg_found: false,
          ffprobe_found: false,
          message: String(err),
        });
      });
  }, []);

  const ingestRawPaths = useCallback(async (rawPaths: string[]) => {
    if (!rawPaths.length || !isTauri()) return;
    let expanded: string[] = [];
    try {
      expanded = await invoke<string[]>("expand_paths", { paths: rawPaths });
    } catch {
      expanded = rawPaths;
    }
    if (!expanded.length) return;

    const addedPaths: string[] = [];
    const freshItems: QueueItem[] = [];
    for (const p of expanded) {
      if (!knownPathsRef.current.has(p)) {
        knownPathsRef.current.add(p);
        addedPaths.push(p);
        freshItems.push({
          path: p,
          fileName: baseName(p),
          status: "analyzing",
          percent: 0,
          detail: "正在探测帧率与掉帧率...",
        });
      }
    }
    if (!freshItems.length) return;

    setItems((prev) => [...prev, ...freshItems]);

    for (const p of addedPaths) {
      if (!knownPathsRef.current.has(p)) continue;
      try {
        const analysis = await invoke<AnalysisResult>("analyze_video_file", { path: p });
        setItems((prev) =>
          prev.map((it) =>
            it.path === p
              ? {
                  ...it,
                  status: "ready",
                  analysis,
                  detail:
                    analysis.plan_mode === "none"
                      ? `未检出明显掉帧 (${analysis.effective_fps_before.toFixed(1)} fps)`
                      : `检出 ${analysis.stall_pct.toFixed(1)}% 静帧 · 需替换 ${analysis.replaced_frames}/${analysis.total_frames} 帧`,
                }
              : it
          )
        );
      } catch (err) {
        setItems((prev) =>
          prev.map((it) =>
            it.path === p
              ? {
                  ...it,
                  status: "error",
                  detail: String(err),
                }
              : it
          )
        );
      }
    }
  }, []);

  // Native OS file/folder drag-drop listener (StrictMode-safe cleanup, single subscription).
  useEffect(() => {
    if (!isTauri()) return;
    let disposed = false;
    let unlisten: (() => void) | undefined;
    try {
      getCurrentWebview()
        .onDragDropEvent((event) => {
          if (event.payload.type === "over") {
            setIsDragging(true);
          } else if (event.payload.type === "leave") {
            setIsDragging(false);
          } else if (event.payload.type === "drop") {
            setIsDragging(false);
            if (!isRunningRef.current) {
              void ingestRawPaths(event.payload.paths);
            }
          }
        })
        .then((fn) => {
          if (disposed) {
            fn();
          } else {
            unlisten = fn;
          }
        })
        .catch(() => {});
    } catch {
      // Ignore outside Tauri runtime.
    }
    return () => {
      disposed = true;
      if (unlisten) unlisten();
    };
  }, [ingestRawPaths]);

  // Live backend progress & file completion events (StrictMode-safe cleanup).
  useEffect(() => {
    if (!isTauri()) return;
    let disposed = false;
    let unlistenProg: (() => void) | undefined;
    let unlistenDone: (() => void) | undefined;

    listen<ProgressUpdate>("repair-progress", (ev) => {
      const u = ev.payload;
      setItems((prev) =>
        prev.map((it) => {
          if (it.path !== u.path) return it;
          let nextStatus: QueueStatus = "processing";
          if (u.stage === "done") nextStatus = "done";
          else if (u.stage === "skipped") nextStatus = "skipped";
          else if (u.stage === "cancelled") nextStatus = "cancelled";
          else if (u.stage === "error") nextStatus = "error";
          return {
            ...it,
            status: nextStatus,
            percent: u.percent,
            detail: u.detail,
          };
        })
      );
    }).then((fn) => {
      if (disposed) fn();
      else unlistenProg = fn;
    });

    listen<RepairOutcome>("repair-file-finished", (ev) => {
      const out = ev.payload;
      setItems((prev) =>
        prev.map((it) =>
          it.path === out.input_path
            ? {
                ...it,
                status: out.status,
                percent: 100,
                outcome: out,
                detail: out.message,
              }
            : it
        )
      );
    }).then((fn) => {
      if (disposed) fn();
      else unlistenDone = fn;
    });

    return () => {
      disposed = true;
      if (unlistenProg) unlistenProg();
      if (unlistenDone) unlistenDone();
    };
  }, []);

  const pickFiles = async () => {
    if (!isTauri()) return;
    const selected = await open({
      multiple: true,
      filters: [{ name: "Video", extensions: ["mp4", "mov", "mkv", "webm", "m4v"] }],
    });
    if (!selected) return;
    const list = Array.isArray(selected) ? selected : [selected];
    await ingestRawPaths(list);
  };

  const pickFolder = async () => {
    if (!isTauri()) return;
    const selected = await open({ directory: true, multiple: false });
    if (typeof selected === "string") {
      await ingestRawPaths([selected]);
    }
  };

  const pickOutputDir = async () => {
    if (!isTauri()) return;
    const selected = await open({ directory: true, multiple: false });
    if (typeof selected === "string") {
      setOutputDir(selected);
    }
  };

  const removeItem = (path: string) => {
    if (isRunning) return;
    knownPathsRef.current.delete(path);
    setItems((prev) => prev.filter((it) => it.path !== path));
  };

  const clearQueue = () => {
    if (isRunning) return;
    knownPathsRef.current.clear();
    setItems([]);
  };

  const startBatch = async () => {
    const runnable = items
      .filter(
        (it) =>
          it.status === "ready" ||
          it.status === "error" ||
          it.status === "cancelled" ||
          it.status === "done" ||
          it.status === "skipped"
      )
      .map((it) => it.path);
    if (!runnable.length || !runtime?.ready) return;

    const runnableSet = new Set(runnable);
    setIsRunning(true);
    setItems((prev) =>
      prev.map((it) =>
        runnableSet.has(it.path)
          ? { ...it, status: "processing", percent: 1, outcome: undefined, detail: "排队等待中..." }
          : it
      )
    );
    let batchError: string | null = null;
    try {
      await invoke<RepairOutcome[]>("run_batch_repair", {
        paths: runnable,
        options: {
          target_mode: targetMode,
          crf,
          output_dir: outputDir.trim() ? outputDir.trim() : null,
          skip_clean: skipClean,
        },
      });
    } catch (err) {
      batchError = String(err);
    } finally {
      setItems((prev) =>
        prev.map((it) => {
          if (!runnableSet.has(it.path) || it.status !== "processing") return it;
          return {
            ...it,
            status: batchError ? "error" : "cancelled",
            percent: 0,
            detail: batchError ? `批处理失败: ${batchError}` : "任务已取消",
          };
        })
      );
      setIsRunning(false);
    }
  };

  const cancelBatch = async () => {
    await invoke("cancel_batch");
  };

  const openPath = async (p: string) => {
    await invoke("open_in_file_manager", { path: p });
  };

  const openPlatform = async () => {
    if (isTauri()) {
      try {
        await invoke("open_external_url", { url: PLATFORM_URL });
        return;
      } catch {
        // Fallback below
      }
    }
    window.open(PLATFORM_URL, "_blank", "noopener,noreferrer");
  };

  const stats = useMemo(() => {
    const done = items.filter((i) => i.status === "done").length;
    const skipped = items.filter((i) => i.status === "skipped").length;
    const dropCount = items.filter((i) => i.analysis && i.analysis.plan_mode !== "none").length;
    const firstDoneOutput = items.find((i) => i.outcome?.output_path)?.outcome?.output_path || "";
    return { total: items.length, done, skipped, dropCount, firstDoneOutput };
  }, [items]);

  const canStart = !isRunning && !!runtime?.ready && items.some((i) => i.status !== "analyzing");

  return (
    <div className="app-shell">
      <header className="topbar">
        <div className="brand">
          <div className="brand-mark" aria-hidden="true">
            <span />
            <span />
            <span />
            <span />
          </div>
          <div>
            <div className="brand-title">FrameFixer</div>
            <div className="brand-sub">HappyWan 掉帧定向修复 · RIFE v4.25 本地全显卡加速</div>
          </div>
        </div>
        <div className="topbar-right">
          <div className={`runtime-pill ${runtime ? (runtime.ready ? "ready" : "error") : ""}`}>
            <span className="dot" />
            <span>{runtime ? runtime.message : "正在检测本地 GPU 与引擎..."}</span>
          </div>
          <button
            type="button"
            className="platform-pill"
            onClick={openPlatform}
            title="打开慧梦 AI 一站式自动短剧与画布平台 (https://www.tapxflow.com/)"
          >
            <span className="platform-tag">慧梦 AI</span>
            <span>tapxflow.com ↗</span>
          </button>
        </div>
      </header>

      <main className="workspace">
        <aside className="sidebar">
          <section className="control-card">
            <div className="control-label">补帧模式</div>
            <div className="segmented cols-2">
              <button
                type="button"
                className={`seg-btn ${targetMode === "smart_24" ? "active" : ""}`}
                disabled={isRunning}
                onClick={() => setTargetMode("smart_24")}
              >
                <span className="seg-main">智能修回 24fps</span>
                <span className="seg-sub">保留 75% 原帧 · 推荐</span>
              </button>
              <button
                type="button"
                className={`seg-btn ${targetMode === "smooth_48" ? "active" : ""}`}
                disabled={isRunning}
                onClick={() => setTargetMode("smooth_48")}
              >
                <span className="seg-main">2倍流畅 48fps</span>
                <span className="seg-sub">先修掉帧再升 2x</span>
              </button>
            </div>
            {targetMode === "smart_24" && (
              <label className="toggle-row">
                <span>无掉帧视频自动跳过（零重编码）</span>
                <input
                  type="checkbox"
                  checked={skipClean}
                  disabled={isRunning}
                  onChange={(e) => setSkipClean(e.target.checked)}
                />
              </label>
            )}
          </section>

          <section className="control-card">
            <div className="control-label">输出画质（透传 BT.709 + 无损音轨）</div>
            <div className="segmented cols-3">
              {QUALITY_PRESETS.map((preset) => (
                <button
                  key={preset.id}
                  type="button"
                  className={`seg-btn ${crf === preset.crf ? "active" : ""}`}
                  disabled={isRunning}
                  onClick={() => setCrf(preset.crf)}
                >
                  <span className="seg-main">{preset.label}</span>
                  <span className="seg-sub">{preset.hint}</span>
                </button>
              ))}
            </div>
          </section>

          <section className="control-card">
            <div className="control-label">输出目录</div>
            <div className="dir-row">
              <div className="dir-box" title={outputDir || "默认输出到原视频所在目录/repaired"}>
                {outputDir || "原目录 / repaired"}
              </div>
              <button type="button" className="btn" disabled={isRunning} onClick={pickOutputDir}>
                选择
              </button>
            </div>
            {outputDir && (
              <button
                type="button"
                className="btn btn-ghost"
                disabled={isRunning}
                onClick={() => setOutputDir("")}
              >
                恢复默认（原目录/repaired）
              </button>
            )}
          </section>

          <div className="promo-card">
            <div className="promo-head">
              <span className="promo-eyebrow">POWERED BY TAPXFLOW</span>
              <span className="promo-domain">tapxflow.com</span>
            </div>
            <div className="promo-title">慧梦 AI · 一站式自动短剧与画布平台</div>
            <div className="promo-desc">
              全流程自动生成短剧，支持可视化 AI 创作画布，聚合全能 2.5 / HappyWan / 万相 3.0 等主流模型，开箱即用。
            </div>
            <button type="button" className="btn promo-btn" onClick={openPlatform}>
              前往 www.tapxflow.com 体验 ↗
            </button>
          </div>
        </aside>

        <section className="queue-area">
          {isDragging && <div className="drag-overlay">松开鼠标导入视频或文件夹</div>}

          <div className="queue-toolbar">
            <div className="toolbar-actions">
              <button type="button" className="btn" disabled={isRunning} onClick={pickFiles}>
                + 添加视频
              </button>
              <button type="button" className="btn" disabled={isRunning} onClick={pickFolder}>
                + 导入文件夹
              </button>
              {items.length > 0 && (
                <button type="button" className="btn btn-ghost" disabled={isRunning} onClick={clearQueue}>
                  清空列表
                </button>
              )}
            </div>
            <div className="queue-stats">
              队列 {stats.total} · 检出掉帧 {stats.dropCount} · 完成 {stats.done}
              {stats.skipped > 0 ? ` · 跳过 ${stats.skipped}` : ""}
            </div>
          </div>

          {items.length === 0 ? (
            <div className={`dropzone ${isDragging ? "dragging" : ""}`}>
              <div className="drop-icon">24p</div>
              <div className="drop-title">把视频或整个文件夹拖到这里</div>
              <div className="drop-sub">
                支持 MP4 / MOV / MKV 批量导入。拖入后自动扫描掉帧率、VFR 封装抖动与硬切点，原始文件不会被覆盖。
              </div>
              <div className="toolbar-actions">
                <button type="button" className="btn btn-primary" onClick={pickFiles}>
                  选择视频文件
                </button>
                <button type="button" className="btn" onClick={pickFolder}>
                  选择文件夹
                </button>
              </div>
            </div>
          ) : (
            <div className="queue-list">
              {items.map((item) => (
                <article key={item.path} className={`item-card ${item.status}`}>
                  <div className="item-head">
                    <div className="item-title-wrap">
                      <div className="item-name" title={item.fileName}>
                        {item.fileName}
                      </div>
                      <div className="item-path" title={item.path}>
                        {item.path}
                      </div>
                    </div>
                    <div className="toolbar-actions">
                      {item.outcome?.output_path && (
                        <button
                          type="button"
                          className="btn"
                          onClick={() => openPath(item.outcome!.output_path)}
                        >
                          打开位置
                        </button>
                      )}
                      <button
                        type="button"
                        className="btn btn-ghost"
                        disabled={isRunning}
                        onClick={() => removeItem(item.path)}
                      >
                        移除
                      </button>
                    </div>
                  </div>

                  {item.analysis && (
                    <div className="item-badges">
                      <span className="badge">
                        {item.analysis.width}×{item.analysis.height} · {item.analysis.duration}s ·{" "}
                        {formatMB(item.analysis.file_size_bytes)}
                      </span>
                      {item.analysis.is_vfr_judder && (
                        <span className="badge warn">VFR {item.analysis.r_frame_rate} -&gt; 24 CFR</span>
                      )}
                      {item.analysis.color_space && (
                        <span className="badge info">{item.analysis.color_space.toUpperCase()}</span>
                      )}
                      {item.outcome?.status === "done" ? (
                        <span className="badge ok">
                          {item.outcome.before_eff_fps.toFixed(1)} -&gt; {item.outcome.after_eff_fps.toFixed(1)} fps ·{" "}
                          {formatMB(item.outcome.output_size_bytes)} · {item.outcome.elapsed_seconds.toFixed(1)}s
                        </span>
                      ) : item.analysis.plan_mode !== "none" ? (
                        <span className="badge warn">
                          {planLabel(item.analysis.plan_mode)} · 实效 {item.analysis.effective_fps_before.toFixed(1)} fps
                        </span>
                      ) : (
                        <span className="badge ok">
                          无明显掉帧 · {item.analysis.effective_fps_before.toFixed(1)} fps
                        </span>
                      )}
                      {item.status === "error" && <span className="badge err">失败</span>}
                    </div>
                  )}

                  <div className="progress-track">
                    <div className="progress-fill" style={{ width: `${Math.round(item.percent)}%` }} />
                  </div>

                  <div className="item-foot">
                    <span className="item-detail" title={item.detail}>
                      {item.detail}
                    </span>
                    <span className="item-detail">{Math.round(item.percent)}%</span>
                  </div>
                </article>
              ))}
            </div>
          )}
        </section>
      </main>

      <footer className="footer">
        <div className="footer-summary">
          输出规格：{targetMode === "smart_24" ? "24fps CFR 定向单槽修补" : "48fps CFR 2x 流畅"} · CRF {crf} ·
          音频无损直拷 ·{" "}
          <button type="button" className="footer-link" onClick={openPlatform}>
            www.tapxflow.com
          </button>
        </div>
        <div className="footer-cta">
          {stats.firstDoneOutput && (
            <button type="button" className="btn" onClick={() => openPath(stats.firstDoneOutput)}>
              打开输出文件夹
            </button>
          )}
          {isRunning ? (
            <button type="button" className="btn btn-danger" onClick={cancelBatch}>
              停止处理
            </button>
          ) : (
            <button type="button" className="btn btn-primary" disabled={!canStart} onClick={startBatch}>
              开始批量修复 ({stats.total})
            </button>
          )}
        </div>
      </footer>
    </div>
  );
}
