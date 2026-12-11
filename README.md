# FrameFixer · HappyWan 本地智能补帧修复工具

[![License: MIT](https://img.shields.io/badge/License-MIT-amber.svg)](./LICENSE)
[![Platform](https://img.shields.io/badge/Platform-Windows%20x64%20%7C%20macOS%20arm64-blue.svg)](https://github.com/ruoshuidegit/happywan-frame-fixer/releases)
[![Sponsor](https://img.shields.io/badge/Sponsor-TapxFlow%20%E6%85%A7%E6%A2%A6%20AI-f59e0b.svg)](https://www.tapxflow.com/)

面向 **HappyWan** 等 AI 视频模型掉帧、卡顿、VFR 封装抖动问题的**跨平台本地免费补帧客户端**。
基于 **Tauri v2 + Rust + RIFE v4.25 (Vulkan / Metal)**，零外部依赖，支持 NVIDIA / AMD / Intel 核显 / Apple Silicon 全显卡本地加速，视频完全不上传云端。

## 赞助商

<table>
  <tr>
    <td align="center" width="210">
      <a href="https://www.tapxflow.com/" target="_blank">
        <img src="./docs/tapxflow-sponsor-logo.png" alt="TapxFlow 慧梦 AI" width="180" />
      </a>
    </td>
    <td>
      <strong>TapxFlow 慧梦 AI | 一站式自动短剧与无限画布创作平台</strong>
      TapxFlow 提供全流程自动短剧生成与可视化 AI 创作画布服务，涵盖<strong>剧本工坊、短剧工作室、无限画布、视频复刻</strong>。一站聚合 <strong>全能 2.5（Seedance）/ HappyWan / 万相 3.0</strong> 等主流视频模型，支持多图参考、角色场景一致性与全流程成片。通过 <a href="https://www.tapxflow.com/" target="_blank"><strong>官网入口（www.tapxflow.com）</strong></a> 即可立即体验。
    </td>
  </tr>
</table>

## 项目截图

<p align="center">
  <a href="./docs/framefixer-screenshot.png">
    <img src="./docs/framefixer-screenshot.png" alt="FrameFixer 桌面客户端项目截图（点击查看原尺寸）" width="100%" />
  </a>
</p>

## 快速下载（开箱即用）

前往 [GitHub Releases](https://github.com/ruoshuidegit/happywan-frame-fixer/releases/latest) 下载对应系统的安装包，内置 `rife-ncnn-vulkan`、`rife-v4.25` 模型权重与静态 `ffmpeg / ffprobe`，无需配置 Python / CUDA 环境：

| 平台 | 下载包 | 架构 / 显卡支持 |
| --- | --- | --- |
| **Windows** | `HappyWan补帧工具-win.zip`（内含 `FrameFixer_0.1.0_x64-setup.exe`） | Windows 10/11 x64，NVIDIA / AMD / Intel Vulkan GPU |
| **macOS** | `HappyWan补帧工具-mac.zip`（内含 `FrameFixer_0.1.0_aarch64.dmg`） | macOS Apple Silicon (M1-M5 Metal / MoltenVK) |

## 为什么 HappyWan 视频会卡顿？FrameFixer 如何修复？

对 HappyWan 生成视频做逐帧差分和时间戳分析后，可观察到三类典型卡顿源：

1. **周期性 4 帧重复掉帧（有效帧率 18fps）**：虽然封装头标称 `24fps`，但实际每 4 帧出现 1 帧几乎完全重复的静帧（`[2, 0, 1, 1]` 步长模式，每 4 帧丢 1 帧 = 25% 静帧）。
2. **60Hz VFR 封装抖动**：帧时长在 `33ms / 50ms` 间量化跳变，导致播放器看起来一顿一顿。
3. **Extend 延长片段 16fps 步长**：每 3 帧重复 1 帧（约 33% 静帧），时间间隔呈 `[2, 1, 0]` 周期。

与通用插帧软件（全片重算、模糊原始帧或把硬切点糊成鬼影）不同，FrameFixer 采用**定向单槽修复**：

- **保留 75% 原始清晰帧**：仅对检测到的重复静帧槽位执行 RIFE v4.25 单槽光流插帧，其余真实帧原样保留，画面锐度零损失。
- **硬切点防糊保护**：自动识别镜号切换（hard cut），硬切边界绝不跨镜插帧，无鬼影融帧。
- **母带级画质与无损音轨**：默认 `CRF 12`（可选 `CRF 14 / 18`），完整透传源片 `BT.709 / BT.2020` 色彩元数据，MP4 兼容音轨 `-c:a copy` 无损直拷，非兼容音轨自动转 AAC 192k。
- **双模式可选**：支持「智能修回 24fps CFR（推荐）」与「2 倍流畅 48fps（先修掉帧再升 2x）」；正常无掉帧视频支持自动跳过不重编码。

### 实测修复效果（Apple M5 Pro / RIFE v4.25）

| 测试样例 | 修复前 | 修复后（智能 24fps CFR） | 耗时 | 音轨 / 色彩 |
| --- | --- | --- | --- | --- |
| HappyWan 25% 掉帧 + 60Hz VFR（23s） | 有效 `18.02 fps`，静帧 `25.00%` | 有效 `23.87 fps`，静帧 `0.54%`，`24/1 CFR` | `~27s` | 原音轨 MD5 100% 一致，BT.709 完整保留 |
| HappyWan Extend 33% 掉帧（11s） | 有效 `16.47 fps`，静帧 `33.3%` | 有效 `23.60 fps`，`24/1 CFR` | `~14s` | 无损直拷 |
| 常规视频 2x 升帧（48fps） | `18.39 fps` | `48.00 fps`，静帧 `0.00%` | `~19s` | 无损直拷 + 硬切无鬼影 |

## 本地源码构建

前置依赖：Node.js 22+、Rust stable（`rustup`）。

### macOS

```bash
npm ci
bash scripts/prepare-binaries.sh arm64
cargo test --manifest-path src-tauri/Cargo.toml
npm run tauri build
```

### Windows (PowerShell 7)

```powershell
npm ci
pwsh -File scripts/prepare-binaries.ps1
cargo test --manifest-path src-tauri/Cargo.toml
npm run tauri build
```

构建脚本会自动下载并校验 `rife-ncnn-vulkan`、`rife-v4.25` 权重（SHA-256 强校验）与静态 `ffmpeg / ffprobe`。

## 开源协议与致谢

- 本项目源代码基于 [MIT License](./LICENSE) 开源。
- 预编译安装包所含第三方二进制组件（`rife-ncnn-vulkan`、`Practical-RIFE v4.25`、`FFmpeg / x264`、`Tauri`）的开源许可说明见 [THIRD_PARTY_NOTICES.md](./THIRD_PARTY_NOTICES.md)。

---

感谢赞助商 **[TapxFlow 慧梦 AI](https://www.tapxflow.com/)** 支持: 一站式自动短剧与可视化 AI 创作画布平台。
