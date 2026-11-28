# PortraitErase 开发规格书（唯一真相源）

## 1. 系统定位与硬件架构
- **目标**：面向商业写真精修的本地高保真 AI 局部擦除系统，支持任意分辨率（网图到亿级像素中画幅），实现非涂抹区 100% 物理零偏差。
- **算力宿主机（Windows）**：RTX 4060 Ti 16GB + 64GB RAM。
  - `sd-server.exe`（`stable-diffusion.cpp` CUDA 预编译版）：监听 `127.0.0.1:8080`。`Qwen3-VL-8B (Q8_0)` 编码器驻留系统内存保色准，`DiT + VAE` 锁在 16GB 显存全速推理。
  - `portrait-erase.exe`（Rust 单文件后端）：监听 `0.0.0.0:3000`，使用 `rust-embed` 内嵌 Web 前端，负责图像裁剪调度、异步转发、羽化回贴与元数据回写。
- **操作端（Mac）**：浏览器直连 `http://<宿主机IP>:3000`，零客户端安装。

---

## 2. 技术栈与目录结构
- **后端（Rust）**：`axum`, `tokio`, `reqwest`, `image`, `imageproc`, `rust-embed`, `img-parts`（无损保留 ICC Profile / EXIF）, `serde`, `serde_json`, `toml`, `uuid`, `rand`, `base64`, `tower-http`。
- **前端（Web）**：零构建依赖原生 `HTML5 + CSS + JS`（位于 `web/`，编译时打进二进制）。

```text
PortraitErase/
├── SPEC.md
├── Cargo.toml
├── config.toml
├── start.bat
├── README.md
├── models/
│   └── loras/
├── web/
│   ├── index.html
│   ├── style.css
│   └── app.js
└── src/
    ├── main.rs        # Axum 路由、静态资源托管、配置加载
    ├── state.rs       # 内存会话、4GB 动态 Undo 栈、异步任务上下文缓存
    ├── image_ops.rs   # 三档尺寸自适应、镜像补边、视觉标记绘制、噪点匹配、羽化回贴、ICC 回写
    └── sd_client.rs   # sd-server 原生异步 Job API 客户端
```

---

## 3. 核心算法与后端协议

### 3.1 内存状态管理 (`src/state.rs`)
- `SessionState`：
  - `original_icc: Option<Vec<u8>>`、`original_exif: Option<Vec<u8>>`（防 Mac 屏 AdobeRGB / Display P3 偏色）。
  - `master_image: RgbaImage`（当前全尺寸无损母版）。
  - `undo_stack: VecDeque<RgbaImage>`：按总内存上限 **4GB**（累加 `width * height * 4` 字节）动态淘汰最旧帧，适配任意尺寸。
- `PendingJob`：缓存已提交给 `sd-server` 的异步任务元数据（关联 `session_id`、裁剪坐标、补边尺寸、原始裁剪图、全尺寸遮罩、是否缩放标记、开始时间），供轮询完成后立即执行回贴。

### 3.2 全尺寸自适应与零偏差流水线 (`src/image_ops.rs`)

1. **代理图策略**：
   - 若 `max(W, H) > 2048`：生成长边 `2048px` 的代理图（JPEG 92%）。
   - 若 `max(W, H) <= 2048`：直接 1:1 原尺寸返回。

2. **三档推理适配策略**：
   - **小图**（`max(W, H) < 1280`）：不裁剪；整图等比放大至长边 `1536px`（命中 Qwen-Image-2.1 画质甜点区，避免小图过饱和）；推理后缩回原尺寸回贴。
   - **中图**（`1280 <= max(W, H) <= 2048`）：不裁剪；整图 1:1 原生像素直出。
   - **大图**（`max(W, H) > 2048`）：将代理 Mask 放大回母版尺寸并二值化，计算白色区域包围盒 `BBox`，向外扩展 `context_multiplier`（默认 `2.2`），强制最小裁剪边长 `min_crop_size`（默认 `1536`，夹紧在原图边界内）：
     - 裁剪框长边 `<= 2048`：**1:1 原生像素直出**（`is_native_1to1 = true`）。
     - 裁剪框长边 `> 2048`：等比缩放到长边 `2048` 推理（`is_native_1to1 = false`）。

3. **32 倍数无损对齐**：
   - 任意分支送推理前，宽高若非 32 的倍数，严禁拉伸；统一在右/下侧做**边缘镜像填充（Reflect Padding）**补齐至最近 32 倍数。
   - 拿到推理结果后，第一步立即裁除填充像素。

4. **可插拔视觉标记绘制（`mask_render_mode`）**：
   - `red_outline`（默认，适配 Pruna LoRA）：在推理尺寸 Mask 上膨胀 `dilate_px`，提取外轮廓环 `outline = dilate(M_dilated, stroke_w) - M_dilated`（`stroke_w = 5px`），**仅在轮廓环画纯亮红 `#FF0000`**，保留物体内部原貌给 Qwen3-VL 观察光影与投影；提示词末尾固定追加 `" The area to edit is outlined in red. Remove the red outline as well."`。
   - `green_fill`（预留给 GooHAI 等绿幕 LoRA）：在膨胀区填充 `#00FF00`。
   - `none`（纯文字无红线模式）：跳过标记绘制，仅靠局部裁剪 + 文字指令擦除（专治紧贴发丝/边缘的极难遮挡）。

5. **物理级零偏差回贴**：
   - 若大图分支触发了缩放：用 `Lanczos3` 将生成图放大回裁剪框原始尺寸，并执行**边缘高频噪点匹配**（采样裁剪框非 Mask 边缘的高频亮度标准差，给生成区补入同频微弱零均值高斯颗粒，消除涂抹塑料感）。
   - 生成回贴遮罩：将全尺寸 `crop_mask` 膨胀至完全覆盖红线外缘（`dilate_px + stroke_w + 4px`），做半径 `feather_px`（默认 `14`）的高斯模糊。
   - 仅按 Alpha 权重将生成块混合回 `master_image`，非涂抹区 100% 保留原始无损像素。

### 3.3 `sd-server` 原生异步协议 (`src/sd_client.rs`)
- **状态检测**：`GET /sdcpp/v1/models/status`
- **提交任务**：`POST /sdcpp/v1/img_gen`
  - `prompt`: 英文指令（默认 `"Remove the object inside the red outline completely, including its shadows and reflections, and seamlessly reconstruct the natural background texture. Keep all other areas strictly unchanged."`，按标记模式决定是否拼接红线尾句）。
  - `negative_prompt`: `""`
  - `width` / `height`: 与送入参考图严格一致（32 的倍数）。
  - `ref_images`: `["data:image/png;base64,..."]`
  - `sample_params`: `{ "sample_steps": steps, "guidance": { "txt_cfg": 1.0 } }`（若配置中指定了 `custom_sigmas` 则附带传入）。
  - `lora`: 结构化 JSON 数组（严禁写入 prompt）：
    - `fast` 档（默认，6 步）：`[{"path": "P-Q-Image-2.1.safetensors", "multiplier": 1.0}, {"path": "P-Q-Image-2.1-Remove-Object-6step.safetensors", "multiplier": 0.7}]`
    - `precision` 档（24 步）：`[{"path": "P-Q-Image-2.1-Remove-Object-Base.safetensors", "multiplier": 1.0}]`
- **进度轮询**：`GET /sdcpp/v1/jobs/{id}`
- **中断任务**：`POST /sdcpp/v1/jobs/{id}/cancel`

### 3.4 后端对外 API (`src/main.rs`)
1. `GET /api/health`：透传检查 `sd-server` 模型是否就绪。
2. `POST /api/upload`：接收原图（放开 body 限制至 150MB），提取 ICC/EXIF，创建会话并返回 `session_id`、原图宽高与代理图访问路径。
3. `GET /api/proxy/:session_id`：返回当前最新代理图（附带防缓存头）。
4. `POST /api/erase`：接收 `session_id`、代理黑白 Mask PNG 及模式/参数，完成裁剪标记后异步提交 `sd-server`，立即返回 `{ "job_id": "..." }`。
5. `GET /api/jobs/:job_id`：向 `sd-server` 查询进度；若已完成，执行“裁除补边 → 补噪（若缩放） → 羽化回贴 → 压入 Undo 栈”，返回 `{ "status": "completed", "telemetry": { "crop_w", "crop_h", "is_native_1to1", "elapsed_ms", "undo_count" } }`；未完成则返回当前进度。
6. `POST /api/jobs/:job_id/cancel`：向 `sd-server` 发送取消指令并清理 `PendingJob`。
7. `POST /api/undo`：弹出上一帧母版并返回最新 `undo_count`。
8. `GET /api/export/:session_id?format=jpg|png`：导出全尺寸母版（JPG 98% 或无损 PNG），使用 `img-parts` 无损回写原图 ICC Profile 与 EXIF。

---

## 4. Mac 写真修图 Web UI 规范 (`web/`)
- **色彩环境**：背景中性深灰 `#1E1E1E`，面板 `#262626`，文字 `#E0E0E0`。
- **双层 Canvas 交互**：底层代理图 + 顶层半透明红笔涂抹（用户按直觉实心涂抹，红线由后端自动提取）；实时渲染随缩放适配的空心圆笔刷光标。
- **Photoshop 快捷键**：
  - `[` / `]`：缩小 / 放大画笔。
  - `空格 + 左键拖拽`：平移画布；`滚轮 / 触控板双指捏合`：以光标为中心缩放（25% ~ 400%）。
  - `Cmd+Z` / `Ctrl+Z`：有未提交笔触时撤销笔触；无笔触时调用 `/api/undo` 撤销上一步修图。
  - `长按 \` 键`：瞬间对比修前/修后（面板同时提供左右分屏滑块开关）。
  - `Enter`：触发擦除；`Esc`：清空当前涂抹。
- **右侧控制面板**：
  - 档位切换：`极速档 (6步·双LoRA)` / `精修档 (24步·Base)`。
  - 勾选框：`纯文字无红线模式`（勾选后 `mask_render_mode = "none"`）。
  - 提示词框 + 3 个预设（`纯擦除杂物/灯架`、`去乱发/肩带`、`去背景路人`），附提示“涂抹请紧贴目标边缘”。
  - 高级参数（默认折叠）：上下文倍数、最小裁剪底线（1536/2048）、羽化强度、擦除 LoRA 权重。
  - 运行态交互：显示真实推理进度条 + **「取消生成」**按钮。
  - 底部状态栏：原图尺寸 | 局部裁剪尺寸 & `[1:1无损 / 缩放补噪 / 整图放大]` 标记 | 耗时 | Undo 步数 | 全尺寸导出（JPG 98% / PNG）。

---

## 5. 配置文件与一键启动模板

### `config.toml`
```toml
[server]
host = "0.0.0.0"
port = 3000
undo_budget_mb = 4096

[sd_server]
base_url = "[http://127.0.0.1:8080](http://127.0.0.1:8080)"
timeout_secs = 300

[loras]
distill_lora = "P-Q-Image-2.1.safetensors"
remove_fast_lora = "P-Q-Image-2.1-Remove-Object-6step.safetensors"
remove_base_lora = "P-Q-Image-2.1-Remove-Object-Base.safetensors"

[defaults]
mask_render_mode = "red_outline" # "red_outline" | "green_fill" | "none"
fast_steps = 6
precision_steps = 24
fast_erase_weight = 0.7
precision_erase_weight = 1.0
min_crop_size = 1536
context_multiplier = 2.2
dilate_px = 10
stroke_w = 5
feather_px = 14
```

### `start.bat`（4060 Ti 16GB + 64GB RAM 硬件调度定案）
```bat
@echo off
chcp 65001 >nul
title PortraitErase - Qwen-Image-2.1 Server

set MODELS_DIR=%~dp0models
set LORAS_DIR=%MODELS_DIR%\loras

echo [1/2] 启动 sd-server (DiT/VAE=CUDA0, Qwen3-VL Q8_0=CPU, FlashAttn=ON, VAE Tiling=ON)...
start "sd-server" /B "%~dp0sd-server.exe" ^
  --listen-ip 127.0.0.1 ^
  --listen-port 8080 ^
  --diffusion-model "%MODELS_DIR%\Qwen-Image-2.1-AD-Q4_K.gguf" ^
  --llm "%MODELS_DIR%\Qwen3-VL-8B-Instruct-Q8_0.gguf" ^
  --llm_vision "%MODELS_DIR%\mmproj-Qwen3-VL-8B-F16.gguf" ^
  --vae "%MODELS_DIR%\qwen_image_vae_fixed.safetensors" ^
  --lora-model-dir "%LORAS_DIR%" ^
  --lora-apply-mode at_runtime ^
  --auto-fit off ^
  --backend diffusion=CUDA0,te=CPU,vae=CUDA0 ^
  --flash-attn off,diffusion=on ^
  --vae-tiling

timeout /t 3 /nobreak >nul

echo [2/2] 启动 PortraitErase Rust 服务...
echo Mac 浏览器请访问以下局域网地址（端口 3000）：
for /f "tokens=2 delims=:" %%a in ('ipconfig ^| findstr /C:"IPv4"') do (
    echo   http://%%a:3000
)
echo.

"%~dp0target\release\portrait-erase.exe"

echo 正在关闭 sd-server...
taskkill /IM sd-server.exe /F >nul 2>&1
pause
```