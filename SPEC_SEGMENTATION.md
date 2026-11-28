# 智能语义选区模块规格书（最终版 · `SPEC_SEGMENTATION.md`）

## 1. 产品定位（实战收敛结论）
* **核心定位**：面向商业摄影精修的 **开放词表语义选区（道具 / 背景 / 穿帮）→ 一键送入 Qwen-Image-2.1 生成式修复与消除**。
* **为什么放弃本地轻量 ONNX 抠人**：实测 `RMBG-1.4` / `FASHN` / `YOLO11n` 在复杂遮挡与低反差棚拍下无法达到商用级交付标准，且无优势对抗 PS 原生「选择主体 / 选择人物」。
* **不可替代价值**：在复杂棚拍图中输入任意词（如 `桌布`、`大叉子`、`电线`、`灯架`、`背景墙`、`路人`），由本机 ComfyUI 现成的 **`SAM 3.1` (`sam3.1_multiplex_fp16.safetensors`)** 在 `~1~1.6s` 内精准绕开前景遮挡物生成选区，一键送入 Qwen-Image-2.1 做**桌布去褶皱、道具消除、穿帮清除、背景展平**；需要精细蒙版调色时可按需开启 Stage-2 **`ViTMatte`**。

## 2. 架构与目录
* **零冗余依赖**：移除 Rust `ort` 与全部本地 ONNX 权重，复用 ComfyUI 统一显存调度（零跨进程 OOM、秒级编译）。
* **后端代码**：
  * `src/comfy_client.rs`：`upload_seg_image()`（每文档仅上传一次画布）+ `segment_text()` / `segment_points()` / `segment_bbox()`（`SAM3_Detect` + 可选 `LayerMask: MaskEdgeUltraDetail V2 (VITMatte)`）。
  * `src/seg/ops.rs`：内置商业修图中文→英文词典映射、`close_and_fill_holes_gray8`（闭运算 + 内部封闭空洞 BFS 填洞，专治花纹/反光道具选一半）、`fast_image_resize` + `rayon` 形态学扩张/羽化。
  * `src/seg/mod.rs`：LRU 按文档与独立通道缓存（支持文本词、`点选1/2...`、`框选1/2...` 多物体并集，同图二次组合/反选/调羽化/花纹补洞 `< 10ms` 纯 CPU 内存计算，支持按需输出 `360px` 窄面板预览与 `1200px` 高清大图预览）。
  * `src/seg/routes.rs`：
    * `GET /api/seg/status`
    * `POST /api/seg/prepare`（接收 UXP 2048px 裸 RGB8 或 FRPC 紧凑 JPEG，上传 ComfyUI 一次并缓存）
    * `GET /api/seg/preview/:doc_id?max_side=1200`（获取无红膜原图底图，支持窄栏与高清弹窗）
    * `POST /api/seg/query`（按语义词触发 `SAM 3.1` 并缓存蒙版）
    * `POST /api/seg/points`（正/负点击提示，支持按 `channel` 多物体分通道缓存）
    * `POST /api/seg/bbox`（拖拽框选提示，低阈值 `0.30` 完整锁定花纹/复杂道具）
    * `POST /api/seg/compose`（CPU 布尔组合 + 可选花纹补洞，输出 `360px`/`1200px` 零 Canvas 红膜预览 JPEG 或 1:1 紧致裁切裸 8-bit 灰度蒙版）
* **UXP 面板**（[ps-uxp-lite/](file:///d:/Qwen-Image-2.1/ps-uxp-lite/)）：
  * `智能选区` Tab：自定义语义词输入（支持「选中」/「排除」）、海马体室内宽泛预设词矩阵、零 Canvas 红膜预览、花纹补洞连片、扩张/羽化微调、可选 `ViTMatte` 开关。
  * **双击放大高清独立选区窗口**（`<dialog>.uxpShowModal` `1080×800` 可调大小）：支持双击预览图或点击右上角 `放大选区 ⤢` 打开，提供 `1200px` 高清大图、**点选 (`+/-`)**、**拖拽框选**、**`+ 新物体` 多物体锁定**、**花纹补洞**，以及关闭后安全写回 PS（`载入 PS 选区` / `送 AI 消除` / `送 AI 修复`）。
  * 双主按钮联动：**`送 AI 消除`**（自动切智能消除）与 **`送 AI 修复/展平`**（桌布/背景自动切去褶皱、服装自动切服装平整）。
