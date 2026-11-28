# PortraitErase v1.0 — Qwen-Image-2.1 商业精修工作台（PS UXP + Web + SAM 3.1）

面向商业摄影精修的本地高保真 AI 局部消除、展平与自由编辑系统，由 **Rust Axum 中间层** 统一调度本机 **ComfyUI**（`Qwen-Image-2.1` + `SAM 3.1` + `ViTMatte` + `VOSR 2.0`），提供 **Photoshop UXP v5 窄栏精简插件 (`ps-uxp-lite`)** 与 **零安装浏览器 Web 工作台 (`web/`)** 双端实时同步体验。

---

## 核心特性（v1.0.0）

- **1:1 零偏移像素级回贴**：非选区像素 100% 保持原图不变，完整保留原图 ICC Profile（sRGB / AdobeRGB / Display P3）与 EXIF 元数据，支持单步 `Ctrl+Z` 撤回与非破坏性智能对象图层。
- **孤海 Qwen-Image-2.1 Turbo 9 步 / Base 24 步双档推理**：
  - 支持「孤海 40% 半透明绿幕 + 万物移除 LoRA」与「一致性锁定 LoRA」自动解耦调度。
  - 内置 IRLS + 接缝环颜色还原、高频噪点匹配；超大选区/整图自动触发 **VOSR 2.0** 高清超分修复与自适应分块 1:1 推理。
- **SAM 3.1 开放词表「智能选区」**（PS 插件 & Web 双端对齐）：
  - 支持任意中英文道具/背景/穿帮词识别（内置海马体室内棚拍宽泛预设词库：`背景墙`、`布幔/帘`、`桌布`、`家具`、`装饰道具`、`绿植花艺`、`电线插座`、`棚拍穿帮`、`路人` 等）。
  - **PS 端双击预览图放大**：通过 UXP 原生 `<dialog>.uxpShowModal` 打开 `1080×800` 可缩放高清选区窗口（`1200px` 清晰原图底图），支持 **点选 (`+/-`)**、**拖拽框选**、**`+ 新物体` 多物体分通道叠加**、**花纹补洞连片**、可选 **Stage-2 ViTMatte 精边**，以及一键联动 **`送 AI 消除`** / **`送 AI 修复/展平`**。
  - **Web 端大画布直接交互**：支持右侧「智能选区」Tab + 左侧 `W`（SAM3 点选）/ `S`（SAM3 拖拽框选）+ `+ 新物体` + `花纹补洞连片`，实时绘制到画布选区并可配合画笔/套索继续微调。
- **跨端实时同步与异步任务队列**：Windows 显卡宿主机运行 Rust 服务，macOS / 局域网 Photoshop 与浏览器共享预设模板、工作流参数与非阻塞异步任务队列。

---

## 项目结构

```text
Qwen-Image-2.1/
├── src/                  # Rust Axum 后端（ComfyUI 编排、1:1 裁剪/校色、SAM 3.1 分割缓存）
│   └── seg/              # SAM 3.1 语义/点选/框选路由、形态学补洞与 CPU 极速红膜合成
├── ps-uxp-lite/          # Photoshop UXP v5 窄栏插件（零构建 Vanilla JS，兼容 Win & macOS PS 24.5+）
├── web/                  # 内嵌 Web 工作台（rust-embed 编译进单文件二进制，与 PS 端 100% 对齐）
├── dist/                 # macOS / Windows 分发包（.ccx 插件安装包与 Mac 联调压缩包）
├── config.toml           # 服务端口、ComfyUI 模型文件名与默认工作流参数
├── start.bat             # Windows 一键启动脚本（自动复用 ComfyUI / 可选 FRPC / 启动 Rust 服务）
├── SPEC.md               # 核心修图流水线规格说明
└── SPEC_SEGMENTATION.md  # SAM 3.1 智能选区模块规格说明
```

---

## 环境要求

1. **ComfyUI**（本地 `http://127.0.0.1:8188`，推荐 16GB+ 显存如 RTX 4060 Ti 16GB）：
   - `Qwen-Image-2.1` Turbo / Base UNET + `qwen3vl_8b` CLIP + `qwen_image_2.1_vae`
   - `Qwen2.1_万物移除Remove_GH.safetensors` & `Qwen2.1 一致性无偏移_GH_V1.0.safetensors`
   - `sam3.1_multiplex_fp16.safetensors`（`SAM3_Detect` 节点）
   - 可选：`LayerMask: MaskEdgeUltraDetail V2 (VITMatte)`、`VOSR2`
2. **Rust 工具链**（仅自行编译时需要，`rustc` 1.75+）
3. **Photoshop 24.5+**（Windows / macOS 均支持）

---

## 编译与启动

### 1. 编译发布版

```bash
cargo build --release
```

编译产物位于 `target/release/portrait-erase.exe`（已通过 `rust-embed` 内嵌 `web/` 全部前端资源）。

### 2. 启动后端服务

双击运行 `start.bat`（或直接运行 `target\release\portrait-erase.exe`）：
- 默认监听 `http://0.0.0.0:3000`
- 浏览器访问 `http://127.0.0.1:3000`（或局域网 `http://<宿主机IP>:3000`）即可打开 Web 工作台
- 如需公网远程访问，可将 `frp/frpc.toml.example` 复制为 `frp/frpc.toml` 并填入你自己的 FRP 配置

### 3. 安装 Photoshop 插件（Windows & macOS）

- **macOS / Windows 一键安装**：直接双击 `dist/Qwen-AI-Retouch-Lite-v1.0.0.ccx` 安装，或使用 `dist/Qwen-AI-Retouch-Lite-v1.0.0-mac-bundle.zip` 内附说明通过终端安装。
- **开发者热重载**：在 Adobe **UXP Developer Tool (UDT)** 中选择 `ps-uxp-lite/manifest.json` 加载。
- 跨机联调时，在插件右上角「设置」中填入 `http://<显卡主机IP>:3000` 并保存即可。
