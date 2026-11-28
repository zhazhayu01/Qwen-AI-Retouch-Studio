# ComfyPS Studio — Photoshop UXP 插件

基于 Stitch 设计系统 (`ComfyUI Photoshop AI Assistant`) 开发的 Adobe Photoshop UXP v5 前端插件，配合本仓库 Rust 中间层 (`portrait-erase`) 统一调度 ComfyUI (`Qwen-Image 2.1` + `RMBG` + `SAM3` + `BGU / 33³ 3D LUT`)。

## 在 Photoshop 中加载运行

1. **启动 Rust 后端服务**：
   - 在项目根目录运行 `cargo run --release` 或 `start.bat`（默认监听 `http://0.0.0.0:3000`）。
   - 如果 Photoshop 在局域网另一台 Mac 上，在插件「设置中心 -> Rust 后端服务地址」填写 `http://<宿主机IP>:3000` 并保存。
2. **使用 Adobe UXP Developer Tool (UDT) 加载插件**：
   - 打开 **Adobe UXP Developer Tool**。
   - 点击 **Add Plugin**，选择 `ps-uxp-plugin/manifest.json`。
   - 点击 **Load**，Photoshop 将自动弹出 `ComfyPS 精修工作台` 面板。
3. **打包分发 (.ccx)**：
   - 在 UDT 中选择插件右侧菜单 `Package...` 即可导出 `.ccx` 安装包分发给修图师团队。

## 浏览器免 PS 快速预览

启动 Rust 后端后，直接在浏览器访问：
- `http://127.0.0.1:3000/uxp/`（完整 UXP 前端预览，自动回退为本地文件选择/PNG 与 `.cube` 下载）

## 已对接的完整功能清单

- **一体化工作台**：读取 PS 当前文档与选区、客片组批量导入与网格选片、6 种选区工具（SAM 魔棒 / 画笔 / 擦除 / 套索 / 矩形 / 椭圆 / 抓手缩放）、RMBG 主体/背景/皮肤一键提取、软通道边缘收扩/透明收紧/羽化与材质引导重算、AI 移除、AI 局部重绘、Rust 非阻塞后台队列（进度/取消/失败一键重试）、原图/样片双模式分屏对比、智能对象无损回写 PS。
- **AI 追色与样片参考池**：公司样片同步与上传、阶段新片/常规品生命周期管理、导入客片自动感知色域匹配 Top 3 样片推荐、三算法实时追色对比（`Qwen 2.1 语义迁移` / `3D LUT 最优传输` / `影调对齐仿色`）、滑块实时预览、整组批量追色、一键生成 33³ `.cube` 并创建原生 PS **颜色查找 (Color Lookup)** 调整图层。
- **设置中心**：Rust/ComfyUI 节点延迟实测与地址热更新、内嵌工作流状态、提示词预设库增删与同步、PS 非破坏性回传与选区同步开关、缓存统计与清理、样片预测加权策略、自定义快捷键绑定。
