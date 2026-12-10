# Third-Party Notices

The source code of **FrameFixer** is licensed under the MIT License (see `LICENSE`).
Prebuilt desktop installers downloaded via `scripts/prepare-binaries.sh` or
`scripts/prepare-binaries.ps1` bundle the following third-party components, which
remain governed by their respective licenses:

1. **rife-ncnn-vulkan** (MIT License)
   - Upstream: https://github.com/TNTwise/rife-ncnn-vulkan (based on https://github.com/nihui/rife-ncnn-vulkan)
   - Bundles the `ncnn` Vulkan inference runtime (BSD-3-Clause) and `Practical-RIFE v4.25` weights (MIT License, https://github.com/hzwer/Practical-RIFE).

2. **FFmpeg & ffprobe (GPL Static Builds)** (GNU GPLv3 / x264 GPLv2+)
   - Windows x64 static build (`ffmpeg-n8.1-latest-win64-gpl-8.1.zip`): https://github.com/FFmpeg-Builds/FFmpeg-Builds
   - macOS arm64/x64 static builds: https://ffmpeg.martin-riedl.de/
   - FFmpeg upstream source code: https://ffmpeg.org/download.html
   - x264 upstream source code: https://www.videolan.org/developers/x264.html
   - Note: Because prebuilt release packages include GPL-licensed FFmpeg binaries compiled with `libx264`, redistribution of those prebuilt bundles is subject to the GNU GPLv3 terms. You may replace the bundled `ffmpeg` / `ffprobe` binaries with any compatible build (including LGPL builds).

3. **Tauri** (MIT / Apache-2.0 License)
   - Upstream: https://github.com/tauri-apps/tauri
