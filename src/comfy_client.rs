use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use rand::Rng;
use reqwest::{multipart, Client};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::Notify;

use crate::sd_client::{HealthStatus, ImgGenRequest, LoraSpec, SdJobState};
use crate::state::ComfyUiConfig;

#[derive(Debug, Clone, Default)]
pub struct ComfyCapabilities {
    pub has_fast_encoder: bool,
    pub has_fast_saver: bool,
    pub has_goohai_encoder: bool,
    pub has_vosr2: bool,
    pub available_loras: Vec<String>,
    pub available_unets: Vec<String>,
    pub available_vaes: Vec<String>,
    pub probed_at: Option<Instant>,
}

#[derive(Debug, Clone)]
struct ComfyLiveProgress {
    progress: f32,
    step: Option<u32>,
    total_steps: Option<u32>,
    stage: String,
    current_node: Option<String>,
    error: Option<String>,
    finished: bool,
    node_started_at: Option<(String, Instant)>,
    node_first_progress_at: Option<(String, Instant)>,
    node_last_progress_at: Option<(String, Instant)>,
    /// (node_id, total_ms, optional (p1_ms, mid_ms, post_ms))
    node_durations_ms: Vec<(String, u64, Option<(u64, u64, u64)>)>,
    updated_at: Instant,
}

#[derive(Clone)]
pub struct ComfyClient {
    base_url: String,
    cfg: ComfyUiConfig,
    http: Client,
    caps: Arc<RwLock<Option<ComfyCapabilities>>>,
    live_progress: Arc<RwLock<HashMap<String, ComfyLiveProgress>>>,
    ws_notify: Arc<Notify>,
}

impl ComfyClient {
    pub fn new(cfg: ComfyUiConfig) -> Self {
        let base_url = cfg.base_url.trim().trim_end_matches('/').to_string();
        let http = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(cfg.timeout_secs.max(10)))
            .build()
            .expect("Failed to initialize ComfyUI HTTP client");
        let live_progress: Arc<RwLock<HashMap<String, ComfyLiveProgress>>> =
            Arc::new(RwLock::new(HashMap::new()));
        let ws_notify = Arc::new(Notify::new());
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let ws_base = base_url.clone();
            let ws_map = live_progress.clone();
            let ws_ntf = ws_notify.clone();
            handle.spawn(async move {
                run_comfy_ws_progress_loop(ws_base, ws_map, ws_ntf).await;
            });
        }
        Self {
            base_url,
            cfg,
            http,
            caps: Arc::new(RwLock::new(None)),
            live_progress,
            ws_notify,
        }
    }

    async fn check_node_exists(&self, node_name: &str) -> bool {
        let url = format!("{}/object_info/{}", self.base_url, node_name);
        if let Ok(r) = self
            .http
            .get(&url)
            .timeout(Duration::from_secs(3))
            .send()
            .await
        {
            if r.status().is_success() {
                if let Ok(j) = r.json::<Value>().await {
                    return j.get(node_name).is_some();
                }
            }
        }
        false
    }

    pub async fn probe_capabilities(&self, force_refresh: bool) -> ComfyCapabilities {
        if !force_refresh {
            if let Ok(guard) = self.caps.read() {
                if let Some(cached) = guard.as_ref() {
                    return cached.clone();
                }
            }
        }

        // Probe all ComfyUI node capabilities in parallel (7x lower latency than sequential GETs)
        let (
            has_fast_encoder,
            has_fast_saver,
            has_goohai_encoder,
            has_vosr2,
            available_loras,
            available_unets,
            available_vaes,
        ) = tokio::join!(
            self.check_node_exists("TextEncodeQwenImage21Fast"),
            self.check_node_exists("SaveImageFastTemp"),
            self.check_node_exists("TextEncodeQwenImage21GH"),
            self.check_node_exists("VOSR2Upscale"),
            self.fetch_combo_choices("LoraLoaderModelOnly", "lora_name"),
            self.fetch_combo_choices("UNETLoader", "unet_name"),
            self.fetch_combo_choices("VAELoader", "vae_name"),
        );

        let caps = ComfyCapabilities {
            has_fast_encoder,
            has_fast_saver,
            has_goohai_encoder,
            has_vosr2,
            available_loras,
            available_unets,
            available_vaes,
            probed_at: Some(Instant::now()),
        };

        if let Ok(mut guard) = self.caps.write() {
            *guard = Some(caps.clone());
        }
        caps
    }

    pub async fn has_vosr2(&self) -> bool {
        let cached = self.probe_capabilities(false).await;
        if cached.has_vosr2 {
            return true;
        }
        // Only re-probe if cache is older than 30s (avoids repeated /object_info storms on every job)
        let stale = cached
            .probed_at
            .map(|t| t.elapsed() > Duration::from_secs(30))
            .unwrap_or(true);
        if !stale {
            return false;
        }
        self.probe_capabilities(true).await.has_vosr2
    }

    async fn fetch_combo_choices(&self, node_name: &str, field_name: &str) -> Vec<String> {
        let url = format!("{}/object_info/{}", self.base_url, node_name);
        let Ok(r) = self
            .http
            .get(&url)
            .timeout(Duration::from_secs(3))
            .send()
            .await
        else {
            return Vec::new();
        };
        if !r.status().is_success() {
            return Vec::new();
        }
        let Ok(j) = r.json::<Value>().await else {
            return Vec::new();
        };
        j.get(node_name)
            .and_then(|n| n.get("input"))
            .and_then(|i| i.get("required"))
            .and_then(|req| req.get(field_name))
            .and_then(|ln| ln.get(0))
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default()
    }

    pub async fn check_health(&self) -> Result<HealthStatus, String> {
        let url = format!("{}/system_stats", self.base_url);
        let resp = self
            .http
            .get(&url)
            .timeout(Duration::from_secs(4))
            .send()
            .await
            .map_err(|e| format!("无法连接 ComfyUI ({}): {}", url, e))?;

        let ok = resp.status().is_success();
        let text = resp.text().await.unwrap_or_default();
        let mut raw: Value = serde_json::from_str(&text)
            .unwrap_or_else(|_| json!({ "raw_text": text }));

        if ok {
            let need_refresh = self
                .caps
                .read()
                .ok()
                .and_then(|g| g.as_ref().and_then(|c| c.probed_at))
                .map(|t| t.elapsed() > Duration::from_secs(30))
                .unwrap_or(true);
            let caps = self.probe_capabilities(need_refresh).await;
            if let Some(obj) = raw.as_object_mut() {
                obj.insert(
                    "capabilities".to_string(),
                    json!({
                        "has_fast_encoder": caps.has_fast_encoder,
                        "has_fast_saver": caps.has_fast_saver,
                        "has_goohai_encoder": caps.has_goohai_encoder,
                        "has_vosr2": caps.has_vosr2,
                        "available_loras": caps.available_loras,
                        "available_unets": caps.available_unets,
                        "available_vaes": caps.available_vaes,
                    }),
                );
            }
        }

        Ok(HealthStatus { sd_ready: ok, raw })
    }

    /// Standalone fast foreground pre-matting via RMBG-2.0 or BiRefNet (~1s).
    pub async fn generate_fg_mask(
        &self,
        image_png: Vec<u8>,
        matting_model: &str,
    ) -> Result<Vec<u8>, String> {
        let upload_name = format!("pe_mat_{}.png", uuid::Uuid::new_v4().simple());
        let uploaded = self.upload_image(&upload_name, image_png).await?;

        let mut graph = serde_json::Map::new();
        graph.insert(
            "4".to_string(),
            json!({
                "class_type": "LoadImage",
                "inputs": { "image": uploaded }
            }),
        );
        graph.insert("30".to_string(), build_matting_node("4", matting_model));
        graph.insert(
            "31".to_string(),
            json!({
                "class_type": "MaskToImage",
                "inputs": { "mask": ["30", 1] }
            }),
        );
        graph.insert(
            "32".to_string(),
            json!({
                "class_type": "PreviewImage",
                "inputs": { "images": ["31", 0] }
            }),
        );

        let url = format!("{}/prompt", self.base_url);
        let payload = json!({
            "prompt": Value::Object(graph),
            "client_id": "portrait-erase-matting"
        });
        let resp = self
            .http
            .post(&url)
            .json(&payload)
            .send()
            .await
            .map_err(|e| format!("提交前景预抠任务失败: {}", e))?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(format!("ComfyUI 预抠工作流被拒绝 ({}): {}", status, text));
        }
        let j: Value = serde_json::from_str(&text)
            .map_err(|e| format!("解析预抠响应失败: {}", e))?;
        let prompt_id = j
            .get("prompt_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| format!("ComfyUI 未返回 prompt_id: {}", text))?
            .to_string();

        // Poll quickly until matting completes (usually ~0.5-3s, or longer on first model download)
        let hist_url = format!("{}/history/{}", self.base_url, prompt_id);
        for _ in 0..360 {
            tokio::time::sleep(Duration::from_millis(300)).await;
            if let Ok(r) = self.http.get(&hist_url).send().await {
                if let Ok(hj) = r.json::<Value>().await {
                    if let Some(entry) = hj.get(&prompt_id) {
                        let st = entry
                            .get("status")
                            .and_then(|s| s.get("status_str"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("");
                        if st == "error" {
                            return Err(extract_comfy_error(entry));
                        }
                        if let Some(m_info) = find_node_output_image(entry, "32") {
                            return self
                                .fetch_view_image(&m_info.0, &m_info.1, &m_info.2)
                                .await;
                        }
                    }
                }
            }
        }
        Err("前景预抠超时，请检查 ComfyUI 终端日志（首次使用新 BiRefNet 模型时可能正在自动下载权重）".to_string())
    }

    /// Fast interactive click-to-segment via native ComfyUI SAM3.1 (`SAM3_Detect`).
    pub async fn segment_point(
        &self,
        image_png: Vec<u8>,
        x: i32,
        y: i32,
    ) -> Result<Vec<u8>, String> {
        let upload_name = format!("pe_sam_{}.png", uuid::Uuid::new_v4().simple());
        let uploaded = self.upload_image(&upload_name, image_png).await?;

        let pos_json = json!([{ "x": x.max(0), "y": y.max(0) }]).to_string();

        let mut graph = serde_json::Map::new();
        graph.insert(
            "1".to_string(),
            json!({
                "class_type": "CheckpointLoaderSimple",
                "inputs": { "ckpt_name": self.cfg.sam3_ckpt }
            }),
        );
        graph.insert(
            "4".to_string(),
            json!({
                "class_type": "LoadImage",
                "inputs": { "image": uploaded }
            }),
        );
        graph.insert(
            "5".to_string(),
            json!({
                "class_type": "PrimitiveString",
                "inputs": { "value": pos_json }
            }),
        );
        graph.insert(
            "30".to_string(),
            json!({
                "class_type": "SAM3_Detect",
                "inputs": {
                    "model": ["1", 0],
                    "image": ["4", 0],
                    "positive_coords": ["5", 0],
                    "threshold": 0.5,
                    "refine_iterations": 2,
                    "individual_masks": false
                }
            }),
        );
        graph.insert(
            "31".to_string(),
            json!({
                "class_type": "MaskToImage",
                "inputs": { "mask": ["30", 0] }
            }),
        );
        graph.insert(
            "32".to_string(),
            json!({
                "class_type": "PreviewImage",
                "inputs": { "images": ["31", 0] }
            }),
        );

        let url = format!("{}/prompt", self.base_url);
        let payload = json!({
            "prompt": Value::Object(graph),
            "client_id": "portrait-erase-sam3"
        });
        let resp = self
            .http
            .post(&url)
            .json(&payload)
            .send()
            .await
            .map_err(|e| format!("提交 SAM3 点选分割失败: {}", e))?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(format!("ComfyUI SAM3 工作流被拒绝 ({}): {}", status, text));
        }
        let j: Value = serde_json::from_str(&text)
            .map_err(|e| format!("解析 SAM3 响应失败: {}", e))?;
        let prompt_id = j
            .get("prompt_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| format!("ComfyUI 未返回 prompt_id: {}", text))?
            .to_string();

        let hist_url = format!("{}/history/{}", self.base_url, prompt_id);
        for _ in 0..200 {
            tokio::time::sleep(Duration::from_millis(180)).await;
            if let Ok(r) = self.http.get(&hist_url).send().await {
                if let Ok(hj) = r.json::<Value>().await {
                    if let Some(entry) = hj.get(&prompt_id) {
                        let st = entry
                            .get("status")
                            .and_then(|s| s.get("status_str"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("");
                        if st == "error" {
                            return Err(extract_comfy_error(entry));
                        }
                        if let Some(m_info) = find_node_output_image(entry, "32") {
                            return self
                                .fetch_view_image(&m_info.0, &m_info.1, &m_info.2)
                                .await;
                        }
                    }
                }
            }
        }
        Err("SAM3 点选分割超时".to_string())
    }

    /// Upload an image once to ComfyUI input folder so subsequent SAM3 text queries skip re-upload.
    pub async fn upload_seg_image(&self, filename: &str, png_bytes: Vec<u8>) -> Result<String, String> {
        self.upload_image(filename, png_bytes).await
    }

    /// Open-vocabulary text-prompted segmentation via ComfyUI SAM 3.1 (`SAM3_Detect`),
    /// with optional Stage-2 `LayerMask: MaskEdgeUltraDetail V2 (VITMatte)` edge refinement.
    pub async fn segment_text(
        &self,
        uploaded_image_name: &str,
        text_prompt: &str,
        threshold: f32,
        refine_iterations: u32,
        use_vitmatte: bool,
    ) -> Result<Vec<u8>, String> {
        let mut graph = serde_json::Map::new();
        graph.insert(
            "1".to_string(),
            json!({
                "class_type": "CheckpointLoaderSimple",
                "inputs": { "ckpt_name": self.cfg.sam3_ckpt }
            }),
        );
        graph.insert(
            "2".to_string(),
            json!({
                "class_type": "CLIPTextEncode",
                "inputs": {
                    "clip": ["1", 1],
                    "text": text_prompt
                }
            }),
        );
        graph.insert(
            "4".to_string(),
            json!({
                "class_type": "LoadImage",
                "inputs": { "image": uploaded_image_name }
            }),
        );
        graph.insert(
            "30".to_string(),
            json!({
                "class_type": "SAM3_Detect",
                "inputs": {
                    "model": ["1", 0],
                    "image": ["4", 0],
                    "conditioning": ["2", 0],
                    "threshold": threshold.clamp(0.05, 0.95),
                    "refine_iterations": refine_iterations.clamp(0, 5),
                    "individual_masks": false
                }
            }),
        );

        let out_node_id = if use_vitmatte {
            graph.insert(
                "35".to_string(),
                json!({
                    "class_type": "LayerMask: MaskEdgeUltraDetail V2",
                    "inputs": {
                        "image": ["4", 0],
                        "mask": ["30", 0],
                        "method": "VITMatte",
                        "mask_grow": 0,
                        "fix_gap": 0,
                        "fix_threshold": 0.75,
                        "edge_erode": 6,
                        "edte_dilate": 8,
                        "black_point": 0.02,
                        "white_point": 0.98,
                        "device": "cuda",
                        "max_megapixels": 4.0
                    }
                }),
            );
            graph.insert(
                "36".to_string(),
                json!({
                    "class_type": "MaskToImage",
                    "inputs": { "mask": ["35", 1] }
                }),
            );
            graph.insert(
                "37".to_string(),
                json!({
                    "class_type": "PreviewImage",
                    "inputs": { "images": ["36", 0] }
                }),
            );
            "37"
        } else {
            graph.insert(
                "31".to_string(),
                json!({
                    "class_type": "MaskToImage",
                    "inputs": { "mask": ["30", 0] }
                }),
            );
            graph.insert(
                "32".to_string(),
                json!({
                    "class_type": "PreviewImage",
                    "inputs": { "images": ["31", 0] }
                }),
            );
            "32"
        };

        let url = format!("{}/prompt", self.base_url);
        let payload = json!({
            "prompt": Value::Object(graph),
            "client_id": "portrait-erase-sam3-text"
        });
        let resp = self
            .http
            .post(&url)
            .json(&payload)
            .send()
            .await
            .map_err(|e| format!("提交 SAM3 语义分割失败: {}", e))?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(format!("ComfyUI SAM3 语义工作流被拒绝 ({}): {}", status, text));
        }
        let j: Value = serde_json::from_str(&text)
            .map_err(|e| format!("解析 SAM3 响应失败: {}", e))?;
        let prompt_id = j
            .get("prompt_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| format!("ComfyUI 未返回 prompt_id: {}", text))?
            .to_string();

        let hist_url = format!("{}/history/{}", self.base_url, prompt_id);
        for _ in 0..300 {
            tokio::time::sleep(Duration::from_millis(120)).await;
            if let Ok(r) = self.http.get(&hist_url).send().await {
                if let Ok(hj) = r.json::<Value>().await {
                    if let Some(entry) = hj.get(&prompt_id) {
                        let st = entry
                            .get("status")
                            .and_then(|s| s.get("status_str"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("");
                        if st == "error" {
                            return Err(extract_comfy_error(entry));
                        }
                        if let Some(m_info) = find_node_output_image(entry, out_node_id) {
                            return self
                                .fetch_view_image(&m_info.0, &m_info.1, &m_info.2)
                                .await;
                        }
                    }
                }
            }
        }
        Err("SAM3 语义分割超时".to_string())
    }

    /// Interactive positive/negative point-prompted segmentation via ComfyUI SAM 3.1 (`SAM3_Detect`),
    /// reusing an already-uploaded image in ComfyUI input folder (`~1s` per click).
    pub async fn segment_points(
        &self,
        uploaded_image_name: &str,
        positive: &[(i32, i32)],
        negative: &[(i32, i32)],
        threshold: f32,
        refine_iterations: u32,
        use_vitmatte: bool,
    ) -> Result<Vec<u8>, String> {
        if positive.is_empty() {
            return Err("点选分割至少需要 1 个正向点击点".to_string());
        }
        let pos_json = Value::Array(
            positive
                .iter()
                .map(|&(x, y)| json!({ "x": x.max(0), "y": y.max(0) }))
                .collect(),
        )
        .to_string();

        let mut graph = serde_json::Map::new();
        graph.insert(
            "1".to_string(),
            json!({
                "class_type": "CheckpointLoaderSimple",
                "inputs": { "ckpt_name": self.cfg.sam3_ckpt }
            }),
        );
        graph.insert(
            "4".to_string(),
            json!({
                "class_type": "LoadImage",
                "inputs": { "image": uploaded_image_name }
            }),
        );
        graph.insert(
            "5".to_string(),
            json!({
                "class_type": "PrimitiveString",
                "inputs": { "value": pos_json }
            }),
        );

        let mut det_inputs = serde_json::Map::new();
        det_inputs.insert("model".to_string(), json!(["1", 0]));
        det_inputs.insert("image".to_string(), json!(["4", 0]));
        det_inputs.insert("positive_coords".to_string(), json!(["5", 0]));
        det_inputs.insert("threshold".to_string(), json!(threshold.clamp(0.05, 0.95)));
        det_inputs.insert(
            "refine_iterations".to_string(),
            json!(refine_iterations.clamp(0, 5)),
        );
        det_inputs.insert("individual_masks".to_string(), json!(false));

        if !negative.is_empty() {
            let neg_json = Value::Array(
                negative
                    .iter()
                    .map(|&(x, y)| json!({ "x": x.max(0), "y": y.max(0) }))
                    .collect(),
            )
            .to_string();
            graph.insert(
                "6".to_string(),
                json!({
                    "class_type": "PrimitiveString",
                    "inputs": { "value": neg_json }
                }),
            );
            det_inputs.insert("negative_coords".to_string(), json!(["6", 0]));
        }

        graph.insert(
            "30".to_string(),
            json!({
                "class_type": "SAM3_Detect",
                "inputs": Value::Object(det_inputs)
            }),
        );

        let out_node_id = if use_vitmatte {
            graph.insert(
                "35".to_string(),
                json!({
                    "class_type": "LayerMask: MaskEdgeUltraDetail V2",
                    "inputs": {
                        "image": ["4", 0],
                        "mask": ["30", 0],
                        "method": "VITMatte",
                        "mask_grow": 0,
                        "fix_gap": 0,
                        "fix_threshold": 0.75,
                        "edge_erode": 6,
                        "edte_dilate": 8,
                        "black_point": 0.02,
                        "white_point": 0.98,
                        "device": "cuda",
                        "max_megapixels": 4.0
                    }
                }),
            );
            graph.insert(
                "36".to_string(),
                json!({
                    "class_type": "MaskToImage",
                    "inputs": { "mask": ["35", 1] }
                }),
            );
            graph.insert(
                "37".to_string(),
                json!({
                    "class_type": "PreviewImage",
                    "inputs": { "images": ["36", 0] }
                }),
            );
            "37"
        } else {
            graph.insert(
                "31".to_string(),
                json!({
                    "class_type": "MaskToImage",
                    "inputs": { "mask": ["30", 0] }
                }),
            );
            graph.insert(
                "32".to_string(),
                json!({
                    "class_type": "PreviewImage",
                    "inputs": { "images": ["31", 0] }
                }),
            );
            "32"
        };

        let url = format!("{}/prompt", self.base_url);
        let payload = json!({
            "prompt": Value::Object(graph),
            "client_id": "portrait-erase-sam3-pts"
        });
        let resp = self
            .http
            .post(&url)
            .json(&payload)
            .send()
            .await
            .map_err(|e| format!("提交 SAM3 点选分割失败: {}", e))?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(format!("ComfyUI SAM3 点选工作流被拒绝 ({}): {}", status, text));
        }
        let j: Value = serde_json::from_str(&text)
            .map_err(|e| format!("解析 SAM3 响应失败: {}", e))?;
        let prompt_id = j
            .get("prompt_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| format!("ComfyUI 未返回 prompt_id: {}", text))?
            .to_string();

        let hist_url = format!("{}/history/{}", self.base_url, prompt_id);
        for _ in 0..300 {
            tokio::time::sleep(Duration::from_millis(120)).await;
            if let Ok(r) = self.http.get(&hist_url).send().await {
                if let Ok(hj) = r.json::<Value>().await {
                    if let Some(entry) = hj.get(&prompt_id) {
                        let st = entry
                            .get("status")
                            .and_then(|s| s.get("status_str"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("");
                        if st == "error" {
                            return Err(extract_comfy_error(entry));
                        }
                        if let Some(m_info) = find_node_output_image(entry, out_node_id) {
                            return self
                                .fetch_view_image(&m_info.0, &m_info.1, &m_info.2)
                                .await;
                        }
                    }
                }
            }
        }
        Err("SAM3 点选分割超时".to_string())
    }

    /// Bounding-box prompted segmentation via ComfyUI SAM 3.1 (`PrimitiveBoundingBox` -> `SAM3_Detect`).
    /// Ideal for patterned/multicolor props drawn directly with PS Marquee (M) or Lasso (L) on full canvas!
    #[allow(clippy::too_many_arguments)]
    pub async fn segment_bbox(
        &self,
        uploaded_image_name: &str,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        threshold: f32,
        refine_iterations: u32,
        use_vitmatte: bool,
    ) -> Result<Vec<u8>, String> {
        let mut graph = serde_json::Map::new();
        graph.insert(
            "1".to_string(),
            json!({
                "class_type": "CheckpointLoaderSimple",
                "inputs": { "ckpt_name": self.cfg.sam3_ckpt }
            }),
        );
        graph.insert(
            "4".to_string(),
            json!({
                "class_type": "LoadImage",
                "inputs": { "image": uploaded_image_name }
            }),
        );
        graph.insert(
            "7".to_string(),
            json!({
                "class_type": "PrimitiveBoundingBox",
                "inputs": {
                    "x": x.max(0),
                    "y": y.max(0),
                    "width": w.max(4),
                    "height": h.max(4)
                }
            }),
        );
        graph.insert(
            "30".to_string(),
            json!({
                "class_type": "SAM3_Detect",
                "inputs": {
                    "model": ["1", 0],
                    "image": ["4", 0],
                    "bboxes": ["7", 0],
                    "threshold": threshold.clamp(0.05, 0.95),
                    "refine_iterations": refine_iterations.clamp(0, 5),
                    "individual_masks": false
                }
            }),
        );

        let out_node_id = if use_vitmatte {
            graph.insert(
                "35".to_string(),
                json!({
                    "class_type": "LayerMask: MaskEdgeUltraDetail V2",
                    "inputs": {
                        "image": ["4", 0],
                        "mask": ["30", 0],
                        "method": "VITMatte",
                        "mask_grow": 0,
                        "fix_gap": 0,
                        "fix_threshold": 0.75,
                        "edge_erode": 6,
                        "edte_dilate": 8,
                        "black_point": 0.02,
                        "white_point": 0.98,
                        "device": "cuda",
                        "max_megapixels": 4.0
                    }
                }),
            );
            graph.insert(
                "36".to_string(),
                json!({
                    "class_type": "MaskToImage",
                    "inputs": { "mask": ["35", 1] }
                }),
            );
            graph.insert(
                "37".to_string(),
                json!({
                    "class_type": "PreviewImage",
                    "inputs": { "images": ["36", 0] }
                }),
            );
            "37"
        } else {
            graph.insert(
                "31".to_string(),
                json!({
                    "class_type": "MaskToImage",
                    "inputs": { "mask": ["30", 0] }
                }),
            );
            graph.insert(
                "32".to_string(),
                json!({
                    "class_type": "PreviewImage",
                    "inputs": { "images": ["31", 0] }
                }),
            );
            "32"
        };

        let url = format!("{}/prompt", self.base_url);
        let payload = json!({
            "prompt": Value::Object(graph),
            "client_id": "portrait-erase-sam3-bbox"
        });
        let resp = self
            .http
            .post(&url)
            .json(&payload)
            .send()
            .await
            .map_err(|e| format!("提交 SAM3 框选吸附失败: {}", e))?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(format!("ComfyUI SAM3 框选工作流被拒绝 ({}): {}", status, text));
        }
        let j: Value = serde_json::from_str(&text)
            .map_err(|e| format!("解析 SAM3 响应失败: {}", e))?;
        let prompt_id = j
            .get("prompt_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| format!("ComfyUI 未返回 prompt_id: {}", text))?
            .to_string();

        let hist_url = format!("{}/history/{}", self.base_url, prompt_id);
        for _ in 0..300 {
            tokio::time::sleep(Duration::from_millis(120)).await;
            if let Ok(r) = self.http.get(&hist_url).send().await {
                if let Ok(hj) = r.json::<Value>().await {
                    if let Some(entry) = hj.get(&prompt_id) {
                        let st = entry
                            .get("status")
                            .and_then(|s| s.get("status_str"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("");
                        if st == "error" {
                            return Err(extract_comfy_error(entry));
                        }
                        if let Some(m_info) = find_node_output_image(entry, out_node_id) {
                            return self
                                .fetch_view_image(&m_info.0, &m_info.1, &m_info.2)
                                .await;
                        }
                    }
                }
            }
        }
        Err("SAM3 框选吸附超时".to_string())
    }

    pub async fn submit_img_gen(&self, req: &ImgGenRequest) -> Result<String, String> {
        if req.ref_images_png.is_empty() && req.ref_images.is_empty() {
            return Err("缺少参考图 ref_images".to_string());
        }

        // 0. Probe ComfyUI capabilities (cached; detects Fast CFG=1 encoder, Fast saver, Turbo UNET, VOSR2 & LoRAs)
        let caps = self.probe_capabilities(false).await;

        // Resolve UNET: prefer Qwen-Image-2.1-Turbo (9-step) in fast mode when installed;
        // otherwise gracefully fall back to Base UNET + 6-step Pruna distill LoRA.
        let mut effective_loras = req.lora.clone();
        let mut effective_sigmas = req.sample_params.custom_sigmas.clone();
        let chosen_unet = if req.use_turbo_unet {
            if let Some(turbo_match) = find_asset_match(&self.cfg.turbo_unet_name, &caps.available_unets) {
                turbo_match
            } else {
                println!(
                    "[WARN] 未检测到 Turbo 模型 {}，自动回退至 Base 模型 + 6步蒸馏 LoRA",
                    self.cfg.turbo_unet_name
                );
                if let Some(distill) = req.fallback_distill_lora.as_ref() {
                    effective_loras.insert(
                        0,
                        LoraSpec {
                            path: distill.clone(),
                            multiplier: 1.0,
                            optional: false,
                        },
                    );
                }
                if req.fallback_6step_sigmas.is_some() {
                    effective_sigmas = req.fallback_6step_sigmas.clone();
                }
                find_asset_match(&self.cfg.unet_name, &caps.available_unets)
                    .unwrap_or_else(|| self.cfg.unet_name.clone())
            }
        } else {
            find_asset_match(&self.cfg.unet_name, &caps.available_unets)
                .unwrap_or_else(|| self.cfg.unet_name.clone())
        };

        // Resolve VAE: prefer official BF16 VAE (exact match to GooHAI), fallback to texture-fix VAE if absent
        let chosen_vae = find_asset_match(&self.cfg.vae_name, &caps.available_vaes)
            .or_else(|| find_asset_match(&self.cfg.vae_fallback_name, &caps.available_vaes))
            .unwrap_or_else(|| self.cfg.vae_name.clone());

        let resolved_loras = resolve_comfy_loras(&effective_loras, &caps.available_loras)?;

        let use_basic_guider = req.sample_params.guidance.txt_cfg <= 1.01;
        let enc_mode = self.cfg.encoder_mode.to_ascii_lowercase();
        let use_fast_encoder = use_basic_guider
            && caps.has_fast_encoder
            && enc_mode != "native"
            && enc_mode != "goohai";
        let use_gh_encoder = !use_fast_encoder
            && match enc_mode.as_str() {
                "goohai" => use_basic_guider,
                "native" => false,
                _ => caps.has_goohai_encoder && use_basic_guider,
            };
        let encoder_name = if use_fast_encoder {
            "TextEncodeQwenImage21Fast"
        } else if use_gh_encoder {
            "TextEncodeQwenImage21GH"
        } else {
            "TextEncodeQwenImage21"
        };
        let saver_name = if caps.has_fast_saver {
            "SaveImageFastTemp"
        } else {
            "PreviewImage"
        };

        println!(
            "[COMFY] unet={} vae={} encoder={} saver={} guider={} loras={:?}",
            chosen_unet,
            chosen_vae,
            encoder_name,
            saver_name,
            if use_basic_guider { "BasicGuider" } else { "CFGGuider" },
            resolved_loras
        );

        // 1. Upload reference images directly from raw PNG bytes (zero redundant Base64 round-trip!)
        let mut uploaded_files: Vec<String> = Vec::new();
        if !req.ref_images_png.is_empty() {
            uploaded_files.reserve(req.ref_images_png.len());
            for (idx, png_bytes) in req.ref_images_png.iter().enumerate() {
                let upload_name = format!("pe_ref{}_{}.png", idx + 1, uuid::Uuid::new_v4().simple());
                let uploaded = self.upload_image(&upload_name, png_bytes.clone()).await?;
                uploaded_files.push(uploaded);
            }
        } else {
            uploaded_files.reserve(req.ref_images.len());
            for (idx, ref_uri) in req.ref_images.iter().enumerate() {
                let b64_clean = match ref_uri.find("base64,") {
                    Some(pos) => &ref_uri[pos + 7..],
                    None => ref_uri.as_str(),
                };
                let png_bytes = BASE64
                    .decode(b64_clean.trim())
                    .map_err(|e| format!("解码参考图 #{} Base64 失败: {}", idx + 1, e))?;

                let upload_name = format!(
                    "pe_ref{}_{}.png",
                    idx + 1,
                    uuid::Uuid::new_v4().simple()
                );
                let uploaded = self.upload_image(&upload_name, png_bytes).await?;
                uploaded_files.push(uploaded);
            }
        }

        // Optional clean unmarked crop upload (for uncontaminated latent anchoring when visual markers are drawn)
        let uploaded_clean_file: Option<String> = if let Some(clean_png) = req.clean_image_png.as_ref() {
            let upload_name = format!("pe_clean_{}.png", uuid::Uuid::new_v4().simple());
            Some(self.upload_image(&upload_name, clean_png.clone()).await?)
        } else {
            None
        };

        // Optional expanded & feathered latent noise_mask upload (locks non-masked regions in latent space!)
        let uploaded_noise_mask_file: Option<String> = if let Some(nm_bytes) = req.noise_mask_png.as_ref() {
            let upload_name = format!("pe_nm_{}.png", uuid::Uuid::new_v4().simple());
            Some(self.upload_image(&upload_name, nm_bytes.clone()).await?)
        } else {
            None
        };

        // 2. Build native ComfyUI Qwen-Image-2.1 workflow graph
        let seed: i64 = if req.seed < 0 {
            rand::thread_rng().gen_range(1..=999_999_999_999_999i64)
        } else {
            req.seed
        };

        let mut graph = serde_json::Map::new();

        // Node 1: UNETLoader (Turbo 9-step or Base Qwen-Image-2.1 int8_convrot)
        graph.insert(
            "1".to_string(),
            json!({
                "class_type": "UNETLoader",
                "inputs": {
                    "unet_name": chosen_unet,
                    "weight_dtype": "default"
                }
            }),
        );

        // Node 2: CLIPLoader (Qwen3-VL-8B int8_convrot)
        graph.insert(
            "2".to_string(),
            json!({
                "class_type": "CLIPLoader",
                "inputs": {
                    "clip_name": self.cfg.clip_name,
                    "type": "qwen_image",
                    "device": "default"
                }
            }),
        );

        // Node 3: VAELoader (official BF16 VAE preferred, auto-fallback to fixed VAE)
        graph.insert(
            "3".to_string(),
            json!({
                "class_type": "VAELoader",
                "inputs": {
                    "vae_name": chosen_vae
                }
            }),
        );

        // Nodes 4, 5, ...: LoadImage for each uploaded reference image
        let mut te_inputs = serde_json::Map::new();
        te_inputs.insert("clip".to_string(), json!(["2", 0]));
        te_inputs.insert("vae".to_string(), json!(["3", 0]));
        te_inputs.insert("prompt".to_string(), json!(req.prompt));
        te_inputs.insert("negative_prompt".to_string(), json!(req.negative_prompt));
        if use_fast_encoder {
            te_inputs.insert("resolution".to_string(), json!(0));
            te_inputs.insert("skip_negative".to_string(), json!(true));
        } else if use_gh_encoder {
            te_inputs.insert("latent_width".to_string(), json!(req.width));
            te_inputs.insert("latent_height".to_string(), json!(req.height));
            te_inputs.insert("mode".to_string(), json!("填充"));
            te_inputs.insert("ref_image_size".to_string(), json!("自动"));
        } else {
            te_inputs.insert("resolution".to_string(), json!(0));
        }

        for (idx, fname) in uploaded_files.iter().enumerate() {
            let load_node_id = (4 + idx).to_string();
            graph.insert(
                load_node_id.clone(),
                json!({
                    "class_type": "LoadImage",
                    "inputs": {
                        "image": fname
                    }
                }),
            );
            let img_src_node = if idx == 0 && req.cutout_before_edit {
                "35".to_string()
            } else {
                load_node_id
            };
            let key = if use_fast_encoder {
                format!("image_{}", idx + 1)
            } else if use_gh_encoder {
                format!("image_{:02}", idx + 1)
            } else {
                format!("images.image_{}", idx + 1)
            };
            te_inputs.insert(key, json!([img_src_node, 0]));
        }

        // Nodes 10.. : LoraLoaderModelOnly chain
        let mut current_model_node = "1".to_string();
        for (idx, (lora_name, multiplier)) in resolved_loras.iter().enumerate() {
            let node_id = (10 + idx).to_string();
            graph.insert(
                node_id.clone(),
                json!({
                    "class_type": "LoraLoaderModelOnly",
                    "inputs": {
                        "model": [current_model_node, 0],
                        "lora_name": lora_name,
                        "strength_model": multiplier
                    }
                }),
            );
            current_model_node = node_id;
        }

        // Node 20: QwenImage21Cache (KV-caches reference images across steps; int8 halves VRAM at bf16 accuracy)
        graph.insert(
            "20".to_string(),
            json!({
                "class_type": "QwenImage21Cache",
                "inputs": {
                    "model": [current_model_node, 0],
                    "device": self.cfg.cache_device,
                    "dtype": self.cfg.cache_dtype
                }
            }),
        );

        // Node 21: TextEncodeQwenImage21Fast (50% faster single-pass CFG=1) / GH / native fallback
        graph.insert(
            "21".to_string(),
            json!({
                "class_type": encoder_name,
                "inputs": Value::Object(te_inputs)
            }),
        );

        // Optional clean latent + SetLatentNoiseMask anchoring (Nodes 7, 8, 17, 18, 19)
        let sampler_latent_ref = if let Some(nm_fname) = uploaded_noise_mask_file {
            let clean_node_id = if let Some(clean_fname) = uploaded_clean_file {
                graph.insert(
                    "7".to_string(),
                    json!({
                        "class_type": "LoadImage",
                        "inputs": { "image": clean_fname }
                    }),
                );
                "7".to_string()
            } else {
                "4".to_string()
            };
            graph.insert(
                "8".to_string(),
                json!({
                    "class_type": "LoadImage",
                    "inputs": { "image": nm_fname }
                }),
            );
            graph.insert(
                "17".to_string(),
                json!({
                    "class_type": "ImageToMask",
                    "inputs": {
                        "image": ["8", 0],
                        "channel": "red"
                    }
                }),
            );
            graph.insert(
                "18".to_string(),
                json!({
                    "class_type": "VAEEncode",
                    "inputs": {
                        "pixels": [clean_node_id, 0],
                        "vae": ["3", 0]
                    }
                }),
            );
            graph.insert(
                "19".to_string(),
                json!({
                    "class_type": "SetLatentNoiseMask",
                    "inputs": {
                        "samples": ["18", 0],
                        "mask": ["17", 0]
                    }
                }),
            );
            json!(["19", 0])
        } else {
            json!(["21", 2])
        };

        // Node 22: BasicGuider (exact match to GooHAI CFG=1 Turbo/Base workflow) or CFGGuider
        if use_basic_guider {
            graph.insert(
                "22".to_string(),
                json!({
                    "class_type": "BasicGuider",
                    "inputs": {
                        "model": ["20", 0],
                        "conditioning": ["21", 0]
                    }
                }),
            );
        } else {
            graph.insert(
                "22".to_string(),
                json!({
                    "class_type": "CFGGuider",
                    "inputs": {
                        "model": ["20", 0],
                        "positive": ["21", 0],
                        "negative": ["21", 1],
                        "cfg": req.sample_params.guidance.txt_cfg
                    }
                }),
            );
        }

        // Node 23: KSamplerSelect
        graph.insert(
            "23".to_string(),
            json!({
                "class_type": "KSamplerSelect",
                "inputs": {
                    "sampler_name": req.sample_params.sample_method
                }
            }),
        );

        // Node 24: ManualSigmas (Turbo 9-step or Pruna 6-step fallback) or BasicScheduler (Base 24-step)
        if let Some(sigmas) = effective_sigmas
            .as_ref()
            .filter(|s| s.len() >= 2)
        {
            let sigmas_str = sigmas
                .iter()
                .map(|v| {
                    if *v == 0.0 {
                        "0".to_string()
                    } else {
                        format!("{}", v)
                    }
                })
                .collect::<Vec<_>>()
                .join(", ");
            graph.insert(
                "24".to_string(),
                json!({
                    "class_type": "ManualSigmas",
                    "inputs": {
                        "sigmas": sigmas_str
                    }
                }),
            );
        } else {
            graph.insert(
                "24".to_string(),
                json!({
                    "class_type": "BasicScheduler",
                    "inputs": {
                        "model": ["20", 0],
                        "scheduler": "simple",
                        "steps": req.sample_params.sample_steps,
                        "denoise": 1.0
                    }
                }),
            );
        }

        // Node 25: RandomNoise
        graph.insert(
            "25".to_string(),
            json!({
                "class_type": "RandomNoise",
                "inputs": {
                    "noise_seed": seed
                }
            }),
        );

        // Node 26: SamplerCustomAdvanced
        graph.insert(
            "26".to_string(),
            json!({
                "class_type": "SamplerCustomAdvanced",
                "inputs": {
                    "noise": ["25", 0],
                    "guider": ["22", 0],
                    "sampler": ["23", 0],
                    "sigmas": ["24", 0],
                    "latent_image": sampler_latent_ref
                }
            }),
        );

        // Node 27: VAEDecode (Pass 1 result)
        graph.insert(
            "27".to_string(),
            json!({
                "class_type": "VAEDecode",
                "inputs": {
                    "samples": ["26", 0],
                    "vae": ["3", 0]
                }
            }),
        );

        // Optional Nodes 30-35: Cutout-first pipeline for flatten_bg!
        // Uses either user's pre-matted & refined fg_mask (Node 6 -> ImageToMask) OR auto RMBG/BiRefNet.
        let mut fg_mask_ref: Option<Value> = None;
        if req.request_fg_mask {
            if let Some(mask_bytes) = req.custom_fg_mask_png.as_ref() {
                let mask_fname = format!("pe_fgm_{}.png", uuid::Uuid::new_v4().simple());
                let uploaded_mask = self.upload_image(&mask_fname, mask_bytes.clone()).await?;
                graph.insert(
                    "6".to_string(),
                    json!({
                        "class_type": "LoadImage",
                        "inputs": { "image": uploaded_mask }
                    }),
                );
                graph.insert(
                    "30".to_string(),
                    json!({
                        "class_type": "ImageToMask",
                        "inputs": {
                            "image": ["6", 0],
                            "channel": "red"
                        }
                    }),
                );
                fg_mask_ref = Some(json!(["30", 0]));
            } else {
                graph.insert(
                    "30".to_string(),
                    build_matting_node("4", &req.matting_model),
                );
                graph.insert(
                    "31".to_string(),
                    json!({
                        "class_type": "MaskToImage",
                        "inputs": { "mask": ["30", 1] }
                    }),
                );
                graph.insert(
                    "32".to_string(),
                    json!({
                        "class_type": "PreviewImage",
                        "inputs": { "images": ["31", 0] }
                    }),
                );
                fg_mask_ref = Some(json!(["30", 1]));
            }

            if req.cutout_before_edit {
                let mref = fg_mask_ref.clone().unwrap();
                graph.insert(
                    "33".to_string(),
                    json!({
                        "class_type": "GrowMask",
                        "inputs": {
                            "mask": mref,
                            "expand": 6,
                            "tapered_corners": true
                        }
                    }),
                );
                graph.insert(
                    "34".to_string(),
                    json!({
                        "class_type": "EmptyImage",
                        "inputs": {
                            "width": 64,
                            "height": 64,
                            "batch_size": 1,
                            "color": 8421504
                        }
                    }),
                );
                graph.insert(
                    "35".to_string(),
                    json!({
                        "class_type": "ImageCompositeMasked",
                        "inputs": {
                            "destination": ["4", 0],
                            "source": ["34", 0],
                            "x": 0,
                            "y": 0,
                            "resize_source": true,
                            "mask": ["33", 0]
                        }
                    }),
                );
            }
        }

        // Optional Pass 2 (Nodes 40-47): Composite original person onto Pass-1 flat empty wall,
        // then run a second Qwen-Image-2.1 semantic pass to restore natural studio shadows,
        // contact shadows, and hair-edge light wrap!
        let final_image_node = if let (Some(h_prompt), Some(mref)) =
            (req.harmonize_prompt.as_ref(), fg_mask_ref.as_ref())
        {
            let seed2: i64 = rand::thread_rng().gen_range(1..=999_999_999_999_999i64);
            graph.insert(
                "40".to_string(),
                json!({
                    "class_type": "ImageCompositeMasked",
                    "inputs": {
                        "destination": ["27", 0],
                        "source": ["4", 0],
                        "x": 0,
                        "y": 0,
                        "resize_source": false,
                        "mask": mref
                    }
                }),
            );
            if use_fast_encoder {
                graph.insert(
                    "41".to_string(),
                    json!({
                        "class_type": "TextEncodeQwenImage21Fast",
                        "inputs": {
                            "clip": ["2", 0],
                            "vae": ["3", 0],
                            "prompt": h_prompt,
                            "negative_prompt": "",
                            "resolution": 0,
                            "skip_negative": true,
                            "image_1": ["40", 0]
                        }
                    }),
                );
            } else {
                graph.insert(
                    "41".to_string(),
                    json!({
                        "class_type": "TextEncodeQwenImage21",
                        "inputs": {
                            "clip": ["2", 0],
                            "vae": ["3", 0],
                            "prompt": h_prompt,
                            "negative_prompt": "",
                            "resolution": 0,
                            "images.image_1": ["40", 0]
                        }
                    }),
                );
            }
            if use_basic_guider {
                graph.insert(
                    "42".to_string(),
                    json!({
                        "class_type": "BasicGuider",
                        "inputs": {
                            "model": ["20", 0],
                            "conditioning": ["41", 0]
                        }
                    }),
                );
            } else {
                graph.insert(
                    "42".to_string(),
                    json!({
                        "class_type": "CFGGuider",
                        "inputs": {
                            "model": ["20", 0],
                            "positive": ["41", 0],
                            "negative": ["41", 1],
                            "cfg": req.sample_params.guidance.txt_cfg
                        }
                    }),
                );
            }
            graph.insert(
                "45".to_string(),
                json!({
                    "class_type": "RandomNoise",
                    "inputs": { "noise_seed": seed2 }
                }),
            );
            graph.insert(
                "46".to_string(),
                json!({
                    "class_type": "SamplerCustomAdvanced",
                    "inputs": {
                        "noise": ["45", 0],
                        "guider": ["42", 0],
                        "sampler": ["23", 0],
                        "sigmas": ["24", 0],
                        "latent_image": ["41", 2]
                    }
                }),
            );
            graph.insert(
                "47".to_string(),
                json!({
                    "class_type": "VAEDecode",
                    "inputs": {
                        "samples": ["46", 0],
                        "vae": ["3", 0]
                    }
                }),
            );
            "47"
        } else {
            "27"
        };

        // Optional Nodes 48-51: VOSR 2.0 one-step HD Restoration when crop was downscaled to fit max_infer_size.
        // 1. Node 48 (ImageCrop) removes 32-multiple reflect padding cleanly -> exact (infer_w, infer_h)
        // 2. Node 49 (ImageScale, bicubic) scales to exact (target_w, target_h) (non-integer exact ratio!)
        // 3. Node 50 (VOSR2ModelLoader) loads VOSR2 bundle in bf16 (ComfyUI auto-offloads Qwen -> peak VRAM ~5GB)
        // 4. Node 51 (VOSR2Upscale, upscale=1, wavelet color alignment, 512/64 DiT tile, 1024/128 VAE tile)
        let output_image_node = if let Some(hd) = req.hd_restore.as_ref() {
            if caps.has_vosr2 {
                let tile_size = self.cfg.vosr2_tile_size.clamp(256, 2048);
                let tile_overlap = self.cfg.vosr2_tile_overlap.min(tile_size.saturating_sub(64));
                let vae_tile_size = self.cfg.vosr2_vae_tile_size.clamp(512, 4096);
                let vae_tile_overlap = self
                    .cfg
                    .vosr2_vae_tile_overlap
                    .min(vae_tile_size.saturating_sub(64));
                let vosr_seed = seed.max(0);
                println!(
                    "[COMFY-VOSR2] unpad={}x{} -> target={}x{} model={} dtype={} align={} tile={}/{} vae_tile={}/{}",
                    hd.infer_w,
                    hd.infer_h,
                    hd.target_w,
                    hd.target_h,
                    self.cfg.vosr2_model,
                    self.cfg.vosr2_dtype,
                    self.cfg.vosr2_color_alignment,
                    tile_size,
                    tile_overlap,
                    vae_tile_size,
                    vae_tile_overlap
                );
                graph.insert(
                    "48".to_string(),
                    json!({
                        "class_type": "ImageCrop",
                        "inputs": {
                            "image": [final_image_node, 0],
                            "width": hd.infer_w,
                            "height": hd.infer_h,
                            "x": 0,
                            "y": 0
                        }
                    }),
                );
                // Qwen-Image-2.1 VAE can output 4-channel RGBA; VOSR2Upscale strictly requires 3-channel RGB.
                graph.insert(
                    "52".to_string(),
                    json!({
                        "class_type": "SplitImageWithAlpha",
                        "inputs": {
                            "image": ["48", 0]
                        }
                    }),
                );
                graph.insert(
                    "49".to_string(),
                    json!({
                        "class_type": "ImageScale",
                        "inputs": {
                            "image": ["52", 0],
                            "upscale_method": "bicubic",
                            "width": hd.target_w,
                            "height": hd.target_h,
                            "crop": "disabled"
                        }
                    }),
                );
                graph.insert(
                    "50".to_string(),
                    json!({
                        "class_type": "VOSR2ModelLoader",
                        "inputs": {
                            "model": self.cfg.vosr2_model,
                            "dtype": self.cfg.vosr2_dtype
                        }
                    }),
                );
                graph.insert(
                    "51".to_string(),
                    json!({
                        "class_type": "VOSR2Upscale",
                        "inputs": {
                            "model": ["50", 0],
                            "image": ["49", 0],
                            "upscale": 1,
                            "seed": vosr_seed,
                            "color_alignment": self.cfg.vosr2_color_alignment,
                            "tile_size": tile_size,
                            "tile_overlap": tile_overlap,
                            "vae_tile_size": vae_tile_size,
                            "vae_tile_overlap": vae_tile_overlap
                        }
                    }),
                );
                "51"
            } else {
                final_image_node
            }
        } else {
            final_image_node
        };

        // Node 28: SaveImageFastTemp (lossless compress_level=0 PNG, 5-10x faster) or PreviewImage fallback
        graph.insert(
            "28".to_string(),
            json!({
                "class_type": saver_name,
                "inputs": {
                    "images": [output_image_node, 0]
                }
            }),
        );

        // 3. Submit to ComfyUI POST /prompt
        let url = format!("{}/prompt", self.base_url);
        let payload = json!({
            "prompt": Value::Object(graph),
            "client_id": "portrait-erase"
        });

        let resp = self
            .http
            .post(&url)
            .json(&payload)
            .send()
            .await
            .map_err(|e| format!("提交 ComfyUI 任务失败: {}", e))?;

        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| format!("读取 ComfyUI 提交响应失败: {}", e))?;

        if !status.is_success() {
            return Err(format!("ComfyUI 拒绝工作流 ({}): {}", status, text));
        }

        let json: Value = serde_json::from_str(&text)
            .map_err(|e| format!("解析 ComfyUI 响应失败: {} (body: {})", e, text))?;

        if let Some(node_errs) = json.get("node_errors").and_then(|v| v.as_object()) {
            if !node_errs.is_empty() {
                return Err(format!("ComfyUI 节点校验失败: {}", text));
            }
        }

        let prompt_id = json
            .get("prompt_id")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .ok_or_else(|| format!("ComfyUI 未返回 prompt_id: {}", text))?;

        Ok(prompt_id)
    }

    async fn upload_image(&self, filename: &str, png_bytes: Vec<u8>) -> Result<String, String> {
        let url = format!("{}/upload/image", self.base_url);
        let part = multipart::Part::bytes(png_bytes)
            .file_name(filename.to_string())
            .mime_str("image/png")
            .map_err(|e| format!("构造上传表单失败: {}", e))?;

        let form = multipart::Form::new()
            .part("image", part)
            .text("type", "input")
            .text("overwrite", "true");

        let resp = self
            .http
            .post(&url)
            .multipart(form)
            .send()
            .await
            .map_err(|e| format!("上传参考图至 ComfyUI 失败: {}", e))?;

        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(format!("ComfyUI 上传图片报错 ({}): {}", status, text));
        }

        let json: Value = serde_json::from_str(&text)
            .map_err(|e| format!("解析 ComfyUI 上传响应失败: {}", e))?;

        let name = json
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or(filename)
            .to_string();
        Ok(name)
    }

    /// Event-driven wait for WebSocket progress or completion (sub-2ms wakeup when ComfyUI finishes!).
    pub async fn wait_for_update(&self, prompt_id: &str, max_wait: Duration) {
        let notified = self.ws_notify.notified();
        if let Ok(guard) = self.live_progress.read() {
            if let Some(lp) = guard.get(prompt_id) {
                if lp.finished || lp.error.is_some() {
                    return;
                }
            }
        }
        let _ = tokio::time::timeout(max_wait, notified).await;
    }

    /// Return & consume formatted per-node ComfyUI execution timings collected via WebSocket.
    pub fn take_node_timings_summary(&self, prompt_id: &str) -> Option<String> {
        let mut guard = self.live_progress.write().ok()?;
        let lp = guard.get_mut(prompt_id)?;
        if lp.node_durations_ms.is_empty() {
            return None;
        }
        let parts: Vec<String> = lp
            .node_durations_ms
            .iter()
            .filter(|(_, ms, _)| *ms >= 5)
            .map(|(nid, ms, sub)| {
                if let Some((p1, mid, post)) = sub {
                    if *ms >= 500 {
                        return format!(
                            "#{}_{}={}ms(p1={},mid={},post={})",
                            nid,
                            short_node_tag(nid),
                            ms,
                            p1,
                            mid,
                            post
                        );
                    }
                }
                format!("#{}_{}={}ms", nid, short_node_tag(nid), ms)
            })
            .collect();
        if parts.is_empty() {
            None
        } else {
            Some(parts.join(" "))
        }
    }

    pub async fn get_job(&self, prompt_id: &str) -> Result<SdJobState, String> {
        // 0. Fast-path: while WebSocket actively reports running (not finished & fresh < 2.5s),
        // avoid redundant HTTP GET /history + /queue round-trips!
        if let Ok(guard) = self.live_progress.read() {
            if let Some(lp) = guard.get(prompt_id) {
                if let Some(ref err_msg) = lp.error {
                    return Ok(SdJobState::Failed {
                        error: err_msg.clone(),
                    });
                }
                if !lp.finished && lp.updated_at.elapsed() < Duration::from_millis(2500) {
                    return Ok(SdJobState::Running {
                        progress: lp.progress.clamp(0.08, 0.99),
                        step: lp.step,
                        total_steps: lp.total_steps,
                        stage: Some(lp.stage.clone()),
                    });
                }
            }
        }

        // 1. Check /history/{prompt_id}
        let hist_url = format!("{}/history/{}", self.base_url, prompt_id);
        let resp = self
            .http
            .get(&hist_url)
            .send()
            .await
            .map_err(|e| format!("查询 ComfyUI 历史记录失败: {}", e))?;

        if resp.status().is_success() {
            let hist_json: Value = resp
                .json()
                .await
                .map_err(|e| format!("解析 ComfyUI 历史 JSON 失败: {}", e))?;

            if let Some(entry) = hist_json.get(prompt_id) {
                let status_str = entry
                    .get("status")
                    .and_then(|s| s.get("status_str"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");

                if status_str == "error" {
                    let msg = extract_comfy_error(entry);
                    return Ok(SdJobState::Failed { error: msg });
                }

                // Look for output image from SaveImageFastTemp / PreviewImage node "28" (and optional fg mask node "32")
                if let Some(img_info) = find_node_output_image(entry, "28")
                    .or_else(|| find_first_output_image(entry))
                {
                    let bytes = self
                        .fetch_view_image(&img_info.0, &img_info.1, &img_info.2)
                        .await?;
                    let fg_mask_bytes = if let Some(m_info) = find_node_output_image(entry, "32") {
                        self.fetch_view_image(&m_info.0, &m_info.1, &m_info.2)
                            .await
                            .ok()
                    } else {
                        None
                    };
                    return Ok(SdJobState::Completed {
                        image_bytes: bytes,
                        fg_mask_bytes,
                    });
                }

                let completed = entry
                    .get("status")
                    .and_then(|s| s.get("completed"))
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                if completed {
                    return Ok(SdJobState::Failed {
                        error: "ComfyUI 任务已完成但未产出图像".to_string(),
                    });
                }
            }
        }

        // 2. Check /queue to distinguish running vs queued vs cancelled
        let queue_url = format!("{}/queue", self.base_url);
        let q_resp = self
            .http
            .get(&queue_url)
            .send()
            .await
            .map_err(|e| format!("查询 ComfyUI 队列失败: {}", e))?;

        if q_resp.status().is_success() {
            let q_json: Value = q_resp.json().await.unwrap_or(Value::Null);
            if queue_contains_prompt(&q_json, "queue_running", prompt_id) {
                if let Ok(guard) = self.live_progress.read() {
                    if let Some(lp) = guard.get(prompt_id) {
                        if let Some(ref err_msg) = lp.error {
                            return Ok(SdJobState::Failed {
                                error: err_msg.clone(),
                            });
                        }
                        return Ok(SdJobState::Running {
                            progress: lp.progress.clamp(0.08, 0.99),
                            step: lp.step,
                            total_steps: lp.total_steps,
                            stage: Some(lp.stage.clone()),
                        });
                    }
                }
                return Ok(SdJobState::Running {
                    progress: 0.12,
                    step: None,
                    total_steps: None,
                    stage: Some("ComfyUI 准备执行...".to_string()),
                });
            }
            if queue_contains_prompt(&q_json, "queue_pending", prompt_id) {
                return Ok(SdJobState::Queued { progress: 0.05 });
            }
        }

        // Re-check history once more in case job just moved from queue_running -> history between calls
        let resp2 = self.http.get(&hist_url).send().await;
        if let Ok(r2) = resp2 {
            if let Ok(hist_json2) = r2.json::<Value>().await {
                if let Some(entry) = hist_json2.get(prompt_id) {
                    if let Some(img_info) = find_node_output_image(entry, "28")
                        .or_else(|| find_first_output_image(entry))
                    {
                        let bytes = self
                            .fetch_view_image(&img_info.0, &img_info.1, &img_info.2)
                            .await?;
                        let fg_mask_bytes =
                            if let Some(m_info) = find_node_output_image(entry, "32") {
                                self.fetch_view_image(&m_info.0, &m_info.1, &m_info.2)
                                    .await
                                    .ok()
                            } else {
                                None
                            };
                        return Ok(SdJobState::Completed {
                            image_bytes: bytes,
                            fg_mask_bytes,
                        });
                    }
                }
            }
        }

        Ok(SdJobState::Cancelled)
    }

    async fn fetch_view_image(
        &self,
        filename: &str,
        subfolder: &str,
        folder_type: &str,
    ) -> Result<Vec<u8>, String> {
        let url = format!("{}/view", self.base_url);
        let resp = self
            .http
            .get(&url)
            .query(&[
                ("filename", filename),
                ("subfolder", subfolder),
                ("type", folder_type),
            ])
            .send()
            .await
            .map_err(|e| format!("下载 ComfyUI 生成图失败: {}", e))?;

        if !resp.status().is_success() {
            return Err(format!("ComfyUI /view 返回错误: {}", resp.status()));
        }
        resp.bytes()
            .await
            .map(|b| b.to_vec())
            .map_err(|e| format!("读取 ComfyUI 图像流失败: {}", e))
    }

    pub async fn cancel_job(&self, prompt_id: &str) -> Result<(), String> {
        // Delete from pending queue if queued
        let _ = self
            .http
            .post(format!("{}/queue", self.base_url))
            .json(&json!({ "delete": [prompt_id] }))
            .send()
            .await;

        // Interrupt currently running prompt
        let _ = self
            .http
            .post(format!("{}/interrupt", self.base_url))
            .send()
            .await;

        Ok(())
    }
}

fn build_matting_node(image_node: &str, model: &str) -> Value {
    let m = model.trim();
    if m.starts_with("BiRefNet") {
        json!({
            "class_type": "BiRefNetRMBG",
            "inputs": {
                "image": [image_node, 0],
                "model": m,
                "mask_blur": 0,
                "mask_offset": 0,
                "invert_output": false,
                "refine_foreground": false,
                "background": "Alpha"
            }
        })
    } else {
        let rmbg_model = if m.is_empty() { "RMBG-2.0" } else { m };
        json!({
            "class_type": "RMBG",
            "inputs": {
                "image": [image_node, 0],
                "model": rmbg_model,
                "sensitivity": 1.0,
                "process_res": 1024,
                "mask_blur": 0,
                "mask_offset": 0,
                "invert_output": false,
                "refine_foreground": false,
                "background": "Alpha"
            }
        })
    }
}

fn queue_contains_prompt(queue_json: &Value, key: &str, prompt_id: &str) -> bool {
    let Some(arr) = queue_json.get(key).and_then(|v| v.as_array()) else {
        return false;
    };
    arr.iter().any(|item| {
        item.as_array()
            .and_then(|row| row.get(1))
            .and_then(|id| id.as_str())
            .map(|s| s == prompt_id)
            .unwrap_or(false)
    })
}

fn find_node_output_image(entry: &Value, node_id: &str) -> Option<(String, String, String)> {
    let outputs = entry.get("outputs")?.as_object()?;
    let node = outputs.get(node_id)?;
    extract_img_tuple(node)
}

fn find_first_output_image(entry: &Value) -> Option<(String, String, String)> {
    let outputs = entry.get("outputs")?.as_object()?;
    if let Some(node28) = outputs.get("28") {
        if let Some(found) = extract_img_tuple(node28) {
            return Some(found);
        }
    }
    for (k, v) in outputs {
        if k == "32" {
            continue;
        }
        if let Some(found) = extract_img_tuple(v) {
            return Some(found);
        }
    }
    None
}

fn extract_img_tuple(node_out: &Value) -> Option<(String, String, String)> {
    let first = node_out.get("images")?.as_array()?.first()?;
    let filename = first.get("filename")?.as_str()?.to_string();
    let subfolder = first
        .get("subfolder")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let folder_type = first
        .get("type")
        .and_then(|v| v.as_str())
        .unwrap_or("temp")
        .to_string();
    Some((filename, subfolder, folder_type))
}

fn extract_comfy_error(entry: &Value) -> String {
    if let Some(msgs) = entry
        .get("status")
        .and_then(|s| s.get("messages"))
        .and_then(|m| m.as_array())
    {
        for msg in msgs {
            if let Some(arr) = msg.as_array() {
                if arr.first().and_then(|v| v.as_str()) == Some("execution_error") {
                    if let Some(info) = arr.get(1) {
                        let node_type = info
                            .get("node_type")
                            .and_then(|v| v.as_str())
                            .unwrap_or("node");
                        let exc = info
                            .get("exception_message")
                            .and_then(|v| v.as_str())
                            .unwrap_or("unknown error");
                        return format!("ComfyUI 执行出错 [{}]: {}", node_type, exc.trim());
                    }
                }
            }
        }
    }
    "ComfyUI 推理执行失败".to_string()
}

/// Resolve configured LoRA filenames against ComfyUI's actual installed LoRA list.
/// Supports subfolder suffix matching (e.g. `qwen\Qwen2.1_万物移除Remove_GH.safetensors`),
/// automatically skips missing optional LoRAs with a warning, and returns an actionable
/// Chinese download prompt if a required LoRA is not yet installed.
fn resolve_comfy_loras(
    requested: &[LoraSpec],
    available: &[String],
) -> Result<Vec<(String, f32)>, String> {
    if available.is_empty() {
        return Ok(requested
            .iter()
            .filter(|l| !l.path.trim().is_empty() && l.multiplier.abs() > 1e-4)
            .map(|l| (l.path.clone(), l.multiplier))
            .collect());
    }

    let mut resolved = Vec::with_capacity(requested.len());
    for spec in requested {
        let want = spec.path.trim();
        if want.is_empty() || spec.multiplier.abs() <= 1e-4 {
            continue;
        }
        let want_norm = want.replace('\\', "/").to_lowercase();
        let want_base = want_norm.rsplit('/').next().unwrap_or(&want_norm);

        let matched = available
            .iter()
            .find(|cand| {
                let c_norm = cand.replace('\\', "/").to_lowercase();
                c_norm == want_norm || c_norm.rsplit('/').next().unwrap_or(&c_norm) == want_base
            })
            .cloned();

        match matched {
            Some(actual_name) => resolved.push((actual_name, spec.multiplier)),
            None if spec.optional => {
                println!(
                    "[WARN] 可选 LoRA 未在 ComfyUI/models/loras 中找到，已自动跳过: {}",
                    want
                );
            }
            None => {
                return Err(format!(
                    "ComfyUI 缺少 LoRA 文件「{}」。请下载放入 ComfyUI/models/loras/（孤海 LoRA 地址：https://huggingface.co/GooHAI/Qwen-image-2.1_loras），或在右侧面板「高级参数」切换擦除引擎。",
                    want
                ));
            }
        }
    }
    Ok(resolved)
}

/// Match a configured model filename (UNET / VAE) against ComfyUI's available list,
/// supporting subfolder suffix matching (e.g. `qwen\qwen_image_2.1_turbo_int8_convrot.safetensors`).
fn find_asset_match(want: &str, available: &[String]) -> Option<String> {
    let w = want.trim();
    if w.is_empty() || available.is_empty() {
        return None;
    }
    let w_norm = w.replace('\\', "/").to_lowercase();
    let w_base = w_norm.rsplit('/').next().unwrap_or(&w_norm);
    available
        .iter()
        .find(|cand| {
            let c_norm = cand.replace('\\', "/").to_lowercase();
            c_norm == w_norm || c_norm.rsplit('/').next().unwrap_or(&c_norm) == w_base
        })
        .cloned()
}

// ==================== Live ComfyUI WebSocket Progress Stream (Zero Extra Crates) ====================

fn parse_comfy_ws_target(base_url: &str) -> Option<(String, String)> {
    let trimmed = base_url.trim().trim_end_matches('/');
    let rest = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("ws://"))?;
    let (host_port, base_path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    if host_port.is_empty() {
        return None;
    }
    let addr = if host_port.contains(':') {
        host_port.to_string()
    } else {
        format!("{}:80", host_port)
    };
    let ws_path = format!("{}/ws?clientId=portrait-erase", base_path.trim_end_matches('/'));
    Some((addr, ws_path))
}

fn describe_comfy_node(node_id: &str) -> (&'static str, f32) {
    match node_id {
        "1" => ("加载主模型 (UNET)...", 0.12),
        "2" => ("加载视觉模型 (CLIP)...", 0.16),
        "3" => ("加载 VAE...", 0.20),
        "4" | "5" | "6" | "7" | "8" => ("载入输入图像...", 0.10),
        "10" | "11" | "12" | "13" | "14" => ("加载 LoRA...", 0.22),
        "17" | "18" | "19" => ("构建潜空间遮罩...", 0.28),
        "20" => ("初始化 KV 缓存...", 0.24),
        "21" => ("编码图像与提示词...", 0.27),
        "22" | "23" | "24" | "25" => ("准备采样器...", 0.30),
        "26" => ("采样推理中...", 0.32),
        "27" => ("VAE 高清解码...", 0.82),
        "28" => ("输出生成图像...", 0.98),
        "30" | "31" | "32" | "33" | "34" | "35" => ("前景分割处理...", 0.25),
        "40" | "41" | "42" | "45" | "46" => ("二次光影融合...", 0.78),
        "47" => ("二次 VAE 解码...", 0.83),
        "48" | "52" => ("裁除填充并转换 RGB...", 0.84),
        "49" => ("VOSR2 预缩放至目标尺寸...", 0.85),
        "50" => ("加载 VOSR2 高清修复模型...", 0.86),
        "51" => ("VOSR2 高清修复中...", 0.87),
        _ => ("执行节点中...", 0.25),
    }
}

fn short_node_tag(node_id: &str) -> &'static str {
    match node_id {
        "1" => "unet",
        "2" => "clip",
        "3" => "vae",
        "4" | "5" | "6" | "7" | "8" => "load",
        "10" | "11" | "12" | "13" | "14" => "lora",
        "17" | "18" | "19" => "nmask",
        "20" => "kvcache",
        "21" => "encode",
        "22" | "23" | "24" | "25" => "prep",
        "26" => "sample",
        "27" => "vaedec",
        "28" => "save",
        "30" | "31" | "32" | "33" | "34" | "35" => "fgseg",
        "40" | "41" | "42" | "45" => "p2prep",
        "46" => "p2sample",
        "47" => "p2vae",
        "48" | "49" | "52" => "vosrprep",
        "50" => "vosrload",
        "51" => "vosr2",
        _ => "node",
    }
}

fn finish_active_node_timer(entry: &mut ComfyLiveProgress, now: Instant) {
    let first_prog = entry.node_first_progress_at.take();
    let last_prog = entry.node_last_progress_at.take();
    if let Some((prev_nid, started)) = entry.node_started_at.take() {
        let ms = now.duration_since(started).as_millis() as u64;
        let sub = match (first_prog, last_prog) {
            (Some((fnid, ft)), Some((lnid, lt))) if fnid == prev_nid && lnid == prev_nid => {
                let p1 = ft.saturating_duration_since(started).as_millis() as u64;
                let mid = lt.saturating_duration_since(ft).as_millis() as u64;
                let post = now.saturating_duration_since(lt).as_millis() as u64;
                Some((p1, mid, post))
            }
            _ => None,
        };
        entry.node_durations_ms.push((prev_nid, ms, sub));
    }
}

fn record_node_progress_tick(entry: &mut ComfyLiveProgress, nid: &str, val: u32, now: Instant) {
    if val == 0 {
        return;
    }
    if nid != "26" && nid != "46" && nid != "51" {
        return;
    }
    let same_first = entry
        .node_first_progress_at
        .as_ref()
        .map(|(k, _)| k.as_str() == nid)
        .unwrap_or(false);
    if !same_first {
        entry.node_first_progress_at = Some((nid.to_string(), now));
    }
    entry.node_last_progress_at = Some((nid.to_string(), now));
}

fn handle_comfy_ws_event(
    text: &str,
    active_prompt_id: &mut Option<String>,
    live_map: &Arc<RwLock<HashMap<String, ComfyLiveProgress>>>,
    ws_notify: &Arc<Notify>,
) {
    let Ok(val) = serde_json::from_str::<Value>(text) else {
        return;
    };
    let ev_type = val.get("type").and_then(|v| v.as_str()).unwrap_or("");
    let Some(data) = val.get("data") else {
        return;
    };

    let pid_opt = data
        .get("prompt_id")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    if let Some(ref pid) = pid_opt {
        *active_prompt_id = Some(pid.clone());
    }
    let Some(pid) = pid_opt.or_else(|| active_prompt_id.clone()) else {
        return;
    };

    let now = Instant::now();
    let mut should_notify = false;
    {
        let Ok(mut map) = live_map.write() else {
            return;
        };

        // Prune stale entries older than 10 minutes
        if map.len() > 64 {
            map.retain(|_, v| now.duration_since(v.updated_at) < Duration::from_secs(600));
        }

        match ev_type {
            "execution_start" => {
                map.insert(
                    pid,
                    ComfyLiveProgress {
                        progress: 0.09,
                        step: None,
                        total_steps: None,
                        stage: "启动 ComfyUI 工作流...".to_string(),
                        current_node: None,
                        error: None,
                        finished: false,
                        node_started_at: None,
                        node_first_progress_at: None,
                        node_last_progress_at: None,
                        node_durations_ms: Vec::with_capacity(16),
                        updated_at: now,
                    },
                );
                should_notify = true;
            }
            "execution_cached" => {
                let entry = map.entry(pid).or_insert_with(|| ComfyLiveProgress {
                    progress: 0.16,
                    step: None,
                    total_steps: None,
                    stage: "复用已缓存模型...".to_string(),
                    current_node: None,
                    error: None,
                    finished: false,
                    node_started_at: None,
                    node_first_progress_at: None,
                    node_last_progress_at: None,
                    node_durations_ms: Vec::with_capacity(16),
                    updated_at: now,
                });
                entry.progress = entry.progress.max(0.16);
                entry.stage = "复用已缓存模型...".to_string();
                entry.updated_at = now;
            }
            "executing" => {
                let node_val = data.get("node");
                if node_val.map(|v| v.is_null()).unwrap_or(true) {
                    if let Some(entry) = map.get_mut(&pid) {
                        finish_active_node_timer(entry, now);
                        entry.progress = 0.99;
                        entry.stage = "推理完成，回传图像...".to_string();
                        entry.current_node = None;
                        entry.finished = true;
                        entry.updated_at = now;
                    }
                    *active_prompt_id = None;
                    should_notify = true;
                } else if let Some(node_id) = node_val.and_then(|v| v.as_str()) {
                    let (label, base_p) = describe_comfy_node(node_id);
                    let stage_text = if label == "执行节点中..." {
                        format!("执行节点 #{}...", node_id)
                    } else {
                        label.to_string()
                    };
                    let entry = map.entry(pid).or_insert_with(|| ComfyLiveProgress {
                        progress: base_p,
                        step: None,
                        total_steps: None,
                        stage: stage_text.clone(),
                        current_node: Some(node_id.to_string()),
                        error: None,
                        finished: false,
                        node_started_at: None,
                        node_first_progress_at: None,
                        node_last_progress_at: None,
                        node_durations_ms: Vec::with_capacity(16),
                        updated_at: now,
                    });
                    finish_active_node_timer(entry, now);
                    entry.node_started_at = Some((node_id.to_string(), now));
                    entry.progress = entry.progress.max(base_p);
                    entry.stage = stage_text;
                    entry.current_node = Some(node_id.to_string());
                    if node_id != "26" && node_id != "46" && node_id != "51" {
                        entry.step = None;
                        entry.total_steps = None;
                    }
                    entry.updated_at = now;
                    should_notify = true;
                }
            }
            "progress" => {
                let val_u = data.get("value").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                let max_u = data.get("max").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                let node_opt = data
                    .get("node")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                if max_u > 0 {
                    let frac = (val_u as f32 / max_u as f32).clamp(0.0, 1.0);
                    let entry = map.entry(pid).or_insert_with(|| ComfyLiveProgress {
                        progress: 0.32,
                        step: Some(val_u),
                        total_steps: Some(max_u),
                        stage: format!("采样推理 {}/{} 步", val_u, max_u),
                        current_node: node_opt.clone(),
                        error: None,
                        finished: false,
                        node_started_at: None,
                        node_first_progress_at: None,
                        node_last_progress_at: None,
                        node_durations_ms: Vec::with_capacity(16),
                        updated_at: now,
                    });
                    let eff_node: String = node_opt
                        .clone()
                        .or_else(|| entry.current_node.clone())
                        .unwrap_or_default();
                    if eff_node == "51" {
                        record_node_progress_tick(entry, "51", val_u, now);
                        entry.progress = 0.87 + frac * 0.11;
                        entry.step = Some(val_u);
                        entry.total_steps = Some(max_u);
                        entry.stage = format!("VOSR2 高清修复 {}/{} 块", val_u, max_u);
                    } else {
                        if !eff_node.is_empty() {
                            record_node_progress_tick(entry, &eff_node, val_u, now);
                        }
                        entry.progress = 0.32 + frac * 0.48;
                        entry.step = Some(val_u);
                        entry.total_steps = Some(max_u);
                        entry.stage = format!("采样推理 {}/{} 步", val_u, max_u);
                    }
                    entry.updated_at = now;
                    should_notify = true;
                }
            }
            "progress_state" => {
                if let Some(nodes) = data.get("nodes").and_then(|v| v.as_object()) {
                    for (nid, nobj) in nodes {
                        let st = nobj.get("state").and_then(|v| v.as_str()).unwrap_or("");
                        if st == "running" {
                            let val_u = nobj.get("value").and_then(|v| v.as_f64()).unwrap_or(0.0);
                            let max_u = nobj.get("max").and_then(|v| v.as_f64()).unwrap_or(0.0);
                            let (label, base_p) = describe_comfy_node(nid);
                            let entry = map.entry(pid.clone()).or_insert_with(|| ComfyLiveProgress {
                                progress: base_p,
                                step: None,
                                total_steps: None,
                                stage: label.to_string(),
                                current_node: Some(nid.clone()),
                                error: None,
                                finished: false,
                                node_started_at: None,
                                node_first_progress_at: None,
                                node_last_progress_at: None,
                                node_durations_ms: Vec::with_capacity(16),
                                updated_at: now,
                            });
                            if entry.current_node.as_deref() != Some(nid.as_str()) {
                                finish_active_node_timer(entry, now);
                                entry.node_started_at = Some((nid.clone(), now));
                            }
                            entry.current_node = Some(nid.clone());
                            if max_u > 1.0 && nid == "51" {
                                let cur_s = val_u.round().max(0.0) as u32;
                                let max_s = max_u.round().max(1.0) as u32;
                                record_node_progress_tick(entry, nid, cur_s, now);
                                let frac = (val_u as f32 / max_u as f32).clamp(0.0, 1.0);
                                entry.progress = 0.87 + frac * 0.11;
                                entry.step = Some(cur_s);
                                entry.total_steps = Some(max_s);
                                entry.stage = format!("VOSR2 高清修复 {}/{} 块", cur_s, max_s);
                            } else if max_u > 1.0 && (nid == "26" || nid == "46") {
                                let cur_s = val_u.round().max(0.0) as u32;
                                let max_s = max_u.round().max(1.0) as u32;
                                record_node_progress_tick(entry, nid, cur_s, now);
                                let frac = (val_u as f32 / max_u as f32).clamp(0.0, 1.0);
                                entry.progress = 0.32 + frac * 0.48;
                                entry.step = Some(cur_s);
                                entry.total_steps = Some(max_s);
                                entry.stage = format!("采样推理 {}/{} 步", cur_s, max_s);
                            } else {
                                entry.progress = entry.progress.max(base_p);
                                entry.stage = label.to_string();
                            }
                            entry.updated_at = now;
                            should_notify = true;
                            break;
                        }
                    }
                }
            }
            "execution_error" => {
                let node_type = data
                    .get("node_type")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Node");
                let exc = data
                    .get("exception_message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("ComfyUI 执行异常");
                let msg = format!("ComfyUI {} 报错: {}", node_type, exc.trim());
                let entry = map.entry(pid).or_insert_with(|| ComfyLiveProgress {
                    progress: 0.0,
                    step: None,
                    total_steps: None,
                    stage: "执行报错".to_string(),
                    current_node: None,
                    error: Some(msg.clone()),
                    finished: true,
                    node_started_at: None,
                    node_first_progress_at: None,
                    node_last_progress_at: None,
                    node_durations_ms: Vec::with_capacity(16),
                    updated_at: now,
                });
                finish_active_node_timer(entry, now);
                entry.error = Some(msg);
                entry.finished = true;
                entry.updated_at = now;
                *active_prompt_id = None;
                should_notify = true;
            }
            _ => {}
        }
    }

    if should_notify {
        ws_notify.notify_waiters();
    }
}

async fn run_comfy_ws_progress_loop(
    base_url: String,
    live_map: Arc<RwLock<HashMap<String, ComfyLiveProgress>>>,
    ws_notify: Arc<Notify>,
) {
    let Some((addr, ws_path)) = parse_comfy_ws_target(&base_url) else {
        return;
    };

    loop {
        if let Err(_) = run_single_ws_session(&addr, &ws_path, &live_map, &ws_notify).await {
            // ComfyUI not running or restarted; retry gently
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

async fn run_single_ws_session(
    addr: &str,
    ws_path: &str,
    live_map: &Arc<RwLock<HashMap<String, ComfyLiveProgress>>>,
    ws_notify: &Arc<Notify>,
) -> Result<(), String> {
    let mut stream = tokio::time::timeout(Duration::from_secs(4), TcpStream::connect(addr))
        .await
        .map_err(|_| "connect timeout".to_string())?
        .map_err(|e| e.to_string())?;

    let req = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n",
        ws_path, addr
    );
    stream
        .write_all(req.as_bytes())
        .await
        .map_err(|e| e.to_string())?;

    // Read HTTP 101 response headers
    let mut hdr_buf = Vec::with_capacity(512);
    let mut byte = [0u8; 1];
    loop {
        stream.read_exact(&mut byte).await.map_err(|e| e.to_string())?;
        hdr_buf.push(byte[0]);
        if hdr_buf.len() >= 4 && &hdr_buf[hdr_buf.len() - 4..] == b"\r\n\r\n" {
            break;
        }
        if hdr_buf.len() > 8192 {
            return Err("WS header too large".to_string());
        }
    }
    let hdr_str = String::from_utf8_lossy(&hdr_buf);
    if !hdr_str.contains("101") {
        return Err("WS upgrade rejected".to_string());
    }

    let mut active_prompt_id: Option<String> = None;
    let mut text_acc: Vec<u8> = Vec::new();
    let mut acc_is_text = false;

    loop {
        let mut h2 = [0u8; 2];
        stream.read_exact(&mut h2).await.map_err(|e| e.to_string())?;
        let fin = (h2[0] & 0x80) != 0;
        let opcode = h2[0] & 0x0F;
        let masked = (h2[1] & 0x80) != 0;
        let len7 = (h2[1] & 0x7F) as u64;

        let payload_len: u64 = if len7 == 126 {
            let mut b2 = [0u8; 2];
            stream.read_exact(&mut b2).await.map_err(|e| e.to_string())?;
            u16::from_be_bytes(b2) as u64
        } else if len7 == 127 {
            let mut b8 = [0u8; 8];
            stream.read_exact(&mut b8).await.map_err(|e| e.to_string())?;
            u64::from_be_bytes(b8)
        } else {
            len7
        };

        let mask_key = if masked {
            let mut mk = [0u8; 4];
            stream.read_exact(&mut mk).await.map_err(|e| e.to_string())?;
            Some(mk)
        } else {
            None
        };

        // Guard against oversized frames (> 16MB)
        if payload_len > 16 * 1024 * 1024 {
            return Err("WS frame too large".to_string());
        }

        let mut payload = vec![0u8; payload_len as usize];
        if payload_len > 0 {
            stream
                .read_exact(&mut payload)
                .await
                .map_err(|e| e.to_string())?;
            if let Some(mk) = mask_key {
                for (i, b) in payload.iter_mut().enumerate() {
                    *b ^= mk[i & 3];
                }
            }
        }

        match opcode {
            0x8 => return Ok(()), // Close
            0x9 => {
                // Ping -> reply with empty masked Pong
                let pong = [0x8Au8, 0x80, 0, 0, 0, 0];
                let _ = stream.write_all(&pong).await;
            }
            0xA => {} // Pong
            0x1 => {
                // Text frame
                if fin {
                    if let Ok(s) = std::str::from_utf8(&payload) {
                        handle_comfy_ws_event(s, &mut active_prompt_id, live_map, ws_notify);
                    }
                    text_acc.clear();
                    acc_is_text = false;
                } else {
                    text_acc.clear();
                    text_acc.extend_from_slice(&payload);
                    acc_is_text = true;
                }
            }
            0x0 => {
                // Continuation frame
                if acc_is_text {
                    text_acc.extend_from_slice(&payload);
                    if fin {
                        if let Ok(s) = std::str::from_utf8(&text_acc) {
                            handle_comfy_ws_event(s, &mut active_prompt_id, live_map, ws_notify);
                        }
                        text_acc.clear();
                        acc_is_text = false;
                    }
                }
            }
            _ => {
                // Binary preview frames (0x2) ignored to save CPU
                if fin {
                    text_acc.clear();
                    acc_is_text = false;
                }
            }
        }
    }
}
