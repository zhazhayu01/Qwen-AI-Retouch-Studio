use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;

#[derive(Clone)]
pub struct SdClient {
    base_url: String,
    http: Client,
}

#[derive(Debug, Clone, Serialize)]
pub struct LoraSpec {
    pub path: String,
    pub multiplier: f32,
    #[serde(skip)]
    pub optional: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct GuidanceParams {
    pub txt_cfg: f32,
}

#[derive(Debug, Clone, Serialize)]
pub struct SampleParams {
    pub sample_method: String,
    pub sample_steps: u32,
    pub guidance: GuidanceParams,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub custom_sigmas: Option<Vec<f32>>,
}

#[derive(Debug, Clone)]
pub struct HdRestoreSpec {
    pub infer_w: u32,
    pub infer_h: u32,
    pub target_w: u32,
    pub target_h: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct ImgGenRequest {
    pub prompt: String,
    pub negative_prompt: String,
    pub width: u32,
    pub height: u32,
    pub seed: i64,
    pub ref_images: Vec<String>,
    /// Direct raw PNG bytes for ComfyUI upload (zero Base64 encode/decode round-trip).
    #[serde(skip)]
    pub ref_images_png: Vec<Vec<u8>>,
    pub sample_params: SampleParams,
    pub lora: Vec<LoraSpec>,
    #[serde(skip)]
    pub use_turbo_unet: bool,
    #[serde(skip)]
    pub fallback_distill_lora: Option<String>,
    #[serde(skip)]
    pub fallback_6step_sigmas: Option<Vec<f32>>,
    #[serde(skip)]
    pub clean_image_png: Option<Vec<u8>>,
    #[serde(skip)]
    pub noise_mask_png: Option<Vec<u8>>,
    #[serde(skip)]
    pub request_fg_mask: bool,
    #[serde(skip)]
    pub cutout_before_edit: bool,
    #[serde(skip)]
    pub matting_model: String,
    #[serde(skip)]
    pub custom_fg_mask_png: Option<Vec<u8>>,
    #[serde(skip)]
    pub harmonize_prompt: Option<String>,
    #[serde(skip)]
    pub hd_restore: Option<HdRestoreSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthStatus {
    pub sd_ready: bool,
    pub raw: Value,
}

#[derive(Debug, Clone)]
pub enum SdJobState {
    Queued {
        progress: f32,
    },
    Running {
        progress: f32,
        step: Option<u32>,
        total_steps: Option<u32>,
        stage: Option<String>,
    },
    Completed {
        image_bytes: Vec<u8>,
        fg_mask_bytes: Option<Vec<u8>>,
    },
    Cancelled,
    Failed {
        error: String,
    },
}

impl SdClient {
    pub fn new(base_url: &str, timeout_secs: u64) -> Self {
        let cleaned = base_url.trim().trim_end_matches('/').to_string();
        let http = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(timeout_secs.max(10)))
            .build()
            .expect("Failed to initialize HTTP client");
        Self {
            base_url: cleaned,
            http,
        }
    }

    pub async fn models_status(&self) -> Result<HealthStatus, String> {
        let url = format!("{}/sdcpp/v1/models/status", self.base_url);
        let resp = self
            .http
            .get(&url)
            .timeout(Duration::from_secs(5))
            .send()
            .await
            .map_err(|e| format!("无法连接 sd-server ({}): {}", url, e))?;

        let ok_status = resp.status().is_success();
        let text = resp
            .text()
            .await
            .map_err(|e| format!("读取 sd-server 响应失败: {}", e))?;

        let raw: Value = serde_json::from_str(&text)
            .unwrap_or_else(|_| serde_json::json!({ "raw_text": text }));

        let sd_ready = if !ok_status {
            false
        } else if let Some(loaded) = raw.get("loaded").and_then(|v| v.as_bool()) {
            loaded
        } else if let Some(ready) = raw.get("ready").and_then(|v| v.as_bool()) {
            ready
        } else if let Some(status) = raw.get("status").and_then(|v| v.as_str()) {
            let s = status.to_ascii_lowercase();
            s == "ready" || s == "loaded" || s == "ok" || s == "idle"
        } else {
            true
        };

        Ok(HealthStatus { sd_ready, raw })
    }

    pub async fn submit_img_gen(&self, req: &ImgGenRequest) -> Result<String, String> {
        let url = format!("{}/sdcpp/v1/img_gen", self.base_url);
        let resp = self
            .http
            .post(&url)
            .json(req)
            .send()
            .await
            .map_err(|e| format!("提交推理任务失败: {}", e))?;

        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| format!("读取任务提交响应失败: {}", e))?;

        if !status.is_success() {
            return Err(format!("sd-server 返回错误 ({}): {}", status, text));
        }

        let json: Value = serde_json::from_str(&text)
            .map_err(|e| format!("解析任务提交 JSON 失败: {} (body: {})", e, text))?;

        let job_id = json
            .get("id")
            .or_else(|| json.get("job_id"))
            .or_else(|| json.get("data").and_then(|d| d.get("id")))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .ok_or_else(|| format!("sd-server 未返回有效 job_id: {}", text))?;

        Ok(job_id)
    }

    pub async fn get_job(&self, job_id: &str) -> Result<SdJobState, String> {
        let url = format!("{}/sdcpp/v1/jobs/{}", self.base_url, job_id);
        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .map_err(|e| format!("查询任务进度失败: {}", e))?;

        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| format!("读取任务状态响应失败: {}", e))?;

        if !status.is_success() {
            return Err(format!("sd-server 查询任务返回错误 ({}): {}", status, text));
        }

        let json: Value = serde_json::from_str(&text)
            .map_err(|e| format!("解析任务状态 JSON 失败: {}", e))?;

        let state_str = json
            .get("status")
            .or_else(|| json.get("state"))
            .and_then(|v| v.as_str())
            .unwrap_or("running")
            .to_ascii_lowercase();

        let (progress, step, total_steps) = extract_progress(&json);

        match state_str.as_str() {
            "completed" | "succeeded" | "done" | "finished" => {
                let b64 = extract_first_image_b64(&json).ok_or_else(|| {
                    format!(
                        "任务已完成，但未在响应中找到生成图像数据: {}",
                        truncate_str(&text, 300)
                    )
                })?;
                let image_bytes = BASE64
                    .decode(b64.trim())
                    .map_err(|e| format!("解码 sd-server 生成图 Base64 失败: {}", e))?;
                Ok(SdJobState::Completed {
                    image_bytes,
                    fg_mask_bytes: None,
                })
            }
            "cancelled" | "canceled" => Ok(SdJobState::Cancelled),
            "failed" | "error" => {
                let err_msg = json
                    .get("error")
                    .and_then(|v| {
                        v.as_str()
                            .map(|s| s.to_string())
                            .or_else(|| v.get("message").and_then(|m| m.as_str()).map(|s| s.to_string()))
                    })
                    .or_else(|| json.get("message").and_then(|v| v.as_str()).map(|s| s.to_string()))
                    .unwrap_or_else(|| "sd-server 推理失败".to_string());
                Ok(SdJobState::Failed { error: err_msg })
            }
            "queued" | "pending" => Ok(SdJobState::Queued { progress }),
            _ => Ok(SdJobState::Running {
                progress,
                step,
                total_steps,
                stage: None,
            }),
        }
    }

    pub async fn cancel_job(&self, job_id: &str) -> Result<(), String> {
        let url = format!("{}/sdcpp/v1/jobs/{}/cancel", self.base_url, job_id);
        let resp = self
            .http
            .post(&url)
            .send()
            .await
            .map_err(|e| format!("发送取消指令失败: {}", e))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(format!("取消任务失败 ({}): {}", status, text));
        }
        Ok(())
    }
}

fn extract_progress(json: &Value) -> (f32, Option<u32>, Option<u32>) {
    let step = json
        .get("step")
        .or_else(|| json.get("current_step"))
        .or_else(|| json.get("progress").and_then(|p| p.get("step")))
        .and_then(|v| v.as_u64())
        .map(|v| v as u32);

    let total_steps = json
        .get("steps")
        .or_else(|| json.get("total_steps"))
        .or_else(|| json.get("progress").and_then(|p| p.get("total_steps")))
        .or_else(|| json.get("progress").and_then(|p| p.get("steps")))
        .and_then(|v| v.as_u64())
        .map(|v| v as u32);

    let raw_progress = json
        .get("progress")
        .and_then(|v| {
            v.as_f64()
                .or_else(|| v.get("percent").and_then(|p| p.as_f64()))
                .or_else(|| v.get("ratio").and_then(|p| p.as_f64()))
        })
        .map(|p| {
            if p > 1.0 {
                (p / 100.0) as f32
            } else {
                p as f32
            }
        });

    let progress = match (raw_progress, step, total_steps) {
        (Some(p), _, _) => p.clamp(0.0, 1.0),
        (None, Some(s), Some(t)) if t > 0 => (s as f32 / t as f32).clamp(0.0, 1.0),
        _ => 0.0,
    };

    (progress, step, total_steps)
}

fn extract_first_image_b64(json: &Value) -> Option<String> {
    let candidates = [
        json.get("result").and_then(|r| r.get("images")),
        json.get("result").and_then(|r| r.get("data")),
        json.get("result"),
        json.get("output").and_then(|o| o.get("images")),
        json.get("output").and_then(|o| o.get("data")),
        json.get("images"),
        json.get("data"),
    ];

    for cand in candidates.into_iter().flatten() {
        if let Some(found) = extract_from_value(cand) {
            return Some(found);
        }
    }
    None
}

fn extract_from_value(val: &Value) -> Option<String> {
    match val {
        Value::String(s) => {
            if s.len() > 64 {
                Some(strip_data_uri(s).to_string())
            } else {
                None
            }
        }
        Value::Array(arr) => {
            for item in arr {
                if let Some(found) = extract_from_value(item) {
                    return Some(found);
                }
            }
            None
        }
        Value::Object(map) => {
            for key in ["b64_json", "image", "data", "base64", "png"] {
                if let Some(v) = map.get(key) {
                    if let Some(found) = extract_from_value(v) {
                        return Some(found);
                    }
                }
            }
            None
        }
        _ => None,
    }
}

fn strip_data_uri(s: &str) -> &str {
    if let Some(pos) = s.find("base64,") {
        &s[pos + 7..]
    } else {
        s
    }
}

fn truncate_str(s: &str, max_len: usize) -> &str {
    if s.len() <= max_len {
        s
    } else {
        &s[..max_len]
    }
}
