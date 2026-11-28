use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use uuid::Uuid;

use crate::image_ops::{
    build_proxy_rgba, generate_skin_mask_png, refine_soft_alpha_mask_png,
};
use crate::queue::QueuedJobSpec;
use crate::sd_client::SdJobState;
use crate::settings_store::{
    clear_dir_contents, dir_size_bytes, format_bytes, settings_file_path, ui_sync_file_path,
    PromptPreset, StudioSettings, UiSyncState,
};
use crate::state::{AppState, JobTelemetry};
use crate::{err_resp, finalize_completed_job, submit_erase_job, EraseRequest};

// ==================== Original Proxy & Redo ====================

pub async fn api_original_proxy(
    State(state): State<Arc<AppState>>,
    Path(session_id): Path<String>,
) -> Result<Response, (StatusCode, Json<Value>)> {
    let session_arc = state
        .get_session(&session_id)
        .ok_or_else(|| err_resp(StatusCode::NOT_FOUND, "会话不存在或已过期".to_string()))?;

    let jpeg_bytes = tokio::task::spawn_blocking(move || {
        let (proxy_rgba, icc_clone) = {
            let guard = session_arc
                .lock()
                .map_err(|_| "会话状态锁异常".to_string())?;
            if let Some(ref cached) = guard.original_proxy_jpeg {
                return Ok::<Vec<u8>, String>(cached.clone());
            }
            (
                build_proxy_rgba(&guard.master_image),
                guard.original_icc.clone(),
            )
        };
        let encoded = crate::image_ops::encode_jpeg_with_icc(&proxy_rgba, 92, icc_clone.as_deref())?;
        if let Ok(mut guard) = session_arc.lock() {
            if guard.original_proxy_jpeg.is_none() {
                guard.original_proxy_jpeg = Some(encoded.clone());
            }
        }
        Ok::<Vec<u8>, String>(encoded)
    })
    .await
    .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, format!("原图代理线程异常: {}", e)))?
    .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("image/jpeg"));
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-store, no-cache"),
    );
    Ok((StatusCode::OK, headers, jpeg_bytes).into_response())
}

#[derive(Debug, Deserialize)]
pub struct SessionIdBody {
    pub session_id: String,
}

pub async fn api_redo(
    State(state): State<Arc<AppState>>,
    Json(req): Json<SessionIdBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let session_arc = state
        .get_session(&req.session_id)
        .ok_or_else(|| err_resp(StatusCode::NOT_FOUND, "会话不存在".to_string()))?;

    let (ok, undo_count, redo_count) = tokio::task::spawn_blocking(move || {
        let mut guard = session_arc
            .lock()
            .map_err(|_| "会话状态锁异常".to_string())?;
        if let Some(next_frame) = guard.pop_redo() {
            let cur = std::mem::replace(&mut guard.master_image, next_frame);
            guard.push_undo_keep_redo(cur);
            guard.invalidate_proxy_cache();
            Ok::<_, String>((true, guard.undo_count(), guard.redo_count()))
        } else {
            Ok((false, guard.undo_count(), 0))
        }
    })
    .await
    .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, format!("重做线程异常: {}", e)))?
    .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    Ok(Json(json!({
        "ok": ok,
        "undo_count": undo_count,
        "redo_count": redo_count,
    })))
}

// ==================== Skin Mask, Soft-Alpha Refinement & Mask Snapshots ====================

pub async fn api_skin_mask(
    State(state): State<Arc<AppState>>,
    Json(req): Json<SessionIdBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let session_arc = state
        .get_session(&req.session_id)
        .ok_or_else(|| err_resp(StatusCode::NOT_FOUND, "会话不存在".to_string()))?;

    let started = Instant::now();
    let mask_png = tokio::task::spawn_blocking(move || {
        let guard = session_arc
            .lock()
            .map_err(|_| "会话状态锁异常".to_string())?;
        generate_skin_mask_png(&guard.master_image)
    })
    .await
    .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, format!("皮肤遮罩线程异常: {}", e)))?
    .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    Ok(Json(json!({
        "mask_base64": format!("data:image/png;base64,{}", BASE64.encode(&mask_png)),
        "elapsed_ms": started.elapsed().as_millis() as u64,
    })))
}

#[derive(Debug, Deserialize)]
pub struct RefineMaskRequest {
    pub mask_base64: String,
    #[serde(default)]
    pub edge_expand_px: i32,
    #[serde(default)]
    pub alpha_tighten: f32,
    #[serde(default)]
    pub feather_px: u32,
    #[serde(default)]
    pub invert: bool,
}

pub async fn api_mask_refine(
    Json(req): Json<RefineMaskRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let clean = match req.mask_base64.find("base64,") {
        Some(idx) => &req.mask_base64[idx + 7..],
        None => req.mask_base64.as_str(),
    };
    let raw = BASE64
        .decode(clean.trim())
        .map_err(|e| err_resp(StatusCode::BAD_REQUEST, format!("遮罩 Base64 解码失败: {}", e)))?;

    let started = Instant::now();
    let refined = tokio::task::spawn_blocking(move || {
        refine_soft_alpha_mask_png(
            &raw,
            req.edge_expand_px,
            req.alpha_tighten,
            req.feather_px,
            req.invert,
        )
    })
    .await
    .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, format!("遮罩精修线程异常: {}", e)))?
    .map_err(|e| err_resp(StatusCode::BAD_REQUEST, e))?;

    Ok(Json(json!({
        "mask_base64": format!("data:image/png;base64,{}", BASE64.encode(&refined)),
        "elapsed_ms": started.elapsed().as_millis() as u64,
    })))
}

#[derive(Debug, Deserialize)]
pub struct SaveMaskBody {
    pub mask_base64: String,
}

pub async fn api_save_session_mask(
    State(state): State<Arc<AppState>>,
    Path(session_id): Path<String>,
    Json(req): Json<SaveMaskBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let session_arc = state
        .get_session(&session_id)
        .ok_or_else(|| err_resp(StatusCode::NOT_FOUND, "会话不存在".to_string()))?;

    let clean = match req.mask_base64.find("base64,") {
        Some(idx) => &req.mask_base64[idx + 7..],
        None => req.mask_base64.as_str(),
    };
    let bytes = BASE64
        .decode(clean.trim())
        .map_err(|e| err_resp(StatusCode::BAD_REQUEST, format!("遮罩 Base64 解码失败: {}", e)))?;
    let len = bytes.len();

    let mut guard = session_arc
        .lock()
        .map_err(|_| err_resp(StatusCode::INTERNAL_SERVER_ERROR, "会话状态锁异常".to_string()))?;
    guard.saved_mask_png = Some(bytes);

    Ok(Json(json!({ "ok": true, "bytes": len })))
}

pub async fn api_get_session_mask(
    State(state): State<Arc<AppState>>,
    Path(session_id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let session_arc = state
        .get_session(&session_id)
        .ok_or_else(|| err_resp(StatusCode::NOT_FOUND, "会话不存在".to_string()))?;

    let guard = session_arc
        .lock()
        .map_err(|_| err_resp(StatusCode::INTERNAL_SERVER_ERROR, "会话状态锁异常".to_string()))?;
    let b64 = guard
        .saved_mask_png
        .as_ref()
        .map(|b| format!("data:image/png;base64,{}", BASE64.encode(b)));

    Ok(Json(json!({
        "ok": true,
        "has_mask": b64.is_some(),
        "mask_base64": b64,
    })))
}

// ==================== Sample Reference Pool & AI Prediction ====================

#[derive(Debug, Deserialize)]
pub struct SampleListQuery {
    pub category: Option<String>,
    pub scene: Option<String>,
    pub q: Option<String>,
}

pub async fn api_samples_list(
    State(state): State<Arc<AppState>>,
    Query(query): Query<SampleListQuery>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let guard = state
        .samples
        .lock()
        .map_err(|_| err_resp(StatusCode::INTERNAL_SERVER_ERROR, "样片库锁异常".to_string()))?;
    let items: Vec<Value> = guard
        .list(
            query.category.as_deref(),
            query.scene.as_deref(),
            query.q.as_deref(),
        )
        .into_iter()
        .map(|s| {
            json!({
                "id": s.id,
                "title": s.title,
                "category": s.category,
                "stage": s.stage,
                "scene": s.scene,
                "note": s.note,
                "pinned": s.pinned,
                "usage_count": s.usage_count,
                "created_at": s.created_at,
                "image_url": format!("/api/samples/{}/image", s.id),
            })
        })
        .collect();
    let counts = guard.counts();
    Ok(Json(json!({
        "ok": true,
        "counts": counts,
        "samples": items,
    })))
}

pub async fn api_sample_image(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Response, (StatusCode, Json<Value>)> {
    let bytes = {
        let guard = state
            .samples
            .lock()
            .map_err(|_| err_resp(StatusCode::INTERNAL_SERVER_ERROR, "样片库锁异常".to_string()))?;
        guard
            .read_image_bytes(&id)
            .map_err(|e| err_resp(StatusCode::NOT_FOUND, e))?
    };

    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("image/jpeg"));
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=3600"),
    );
    Ok((StatusCode::OK, headers, bytes).into_response())
}

#[derive(Debug, Deserialize)]
pub struct AddSampleBody {
    pub title: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub stage: String,
    #[serde(default)]
    pub scene: String,
    #[serde(default)]
    pub note: String,
    pub image_base64: String,
}

pub async fn api_samples_add(
    State(state): State<Arc<AppState>>,
    Json(req): Json<AddSampleBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let clean = match req.image_base64.find("base64,") {
        Some(idx) => &req.image_base64[idx + 7..],
        None => req.image_base64.as_str(),
    };
    let raw = BASE64
        .decode(clean.trim())
        .map_err(|e| err_resp(StatusCode::BAD_REQUEST, format!("样片 Base64 解码失败: {}", e)))?;

    let item = {
        let mut guard = state
            .samples
            .lock()
            .map_err(|_| err_resp(StatusCode::INTERNAL_SERVER_ERROR, "样片库锁异常".to_string()))?;
        guard
            .add_sample(
                req.title,
                req.category,
                req.stage,
                req.scene,
                req.note,
                &raw,
            )
            .map_err(|e| err_resp(StatusCode::BAD_REQUEST, e))?
    };

    Ok(Json(json!({
        "ok": true,
        "sample": {
            "id": item.id,
            "title": item.title,
            "category": item.category,
            "stage": item.stage,
            "scene": item.scene,
            "note": item.note,
            "pinned": item.pinned,
            "usage_count": item.usage_count,
            "image_url": format!("/api/samples/{}/image", item.id),
        }
    })))
}

#[derive(Debug, Deserialize)]
pub struct UpdateSampleBody {
    pub title: Option<String>,
    pub category: Option<String>,
    pub stage: Option<String>,
    pub scene: Option<String>,
    pub note: Option<String>,
    pub pinned: Option<bool>,
    #[serde(default)]
    pub inc_usage: bool,
}

pub async fn api_samples_update(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<UpdateSampleBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let item = {
        let mut guard = state
            .samples
            .lock()
            .map_err(|_| err_resp(StatusCode::INTERNAL_SERVER_ERROR, "样片库锁异常".to_string()))?;
        guard
            .update_sample(
                &id,
                req.title,
                req.category,
                req.stage,
                req.scene,
                req.note,
                req.pinned,
                req.inc_usage,
            )
            .map_err(|e| err_resp(StatusCode::NOT_FOUND, e))?
    };

    Ok(Json(json!({
        "ok": true,
        "sample": {
            "id": item.id,
            "title": item.title,
            "category": item.category,
            "stage": item.stage,
            "scene": item.scene,
            "note": item.note,
            "pinned": item.pinned,
            "usage_count": item.usage_count,
            "image_url": format!("/api/samples/{}/image", item.id),
        }
    })))
}

pub async fn api_samples_delete(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let mut guard = state
        .samples
        .lock()
        .map_err(|_| err_resp(StatusCode::INTERNAL_SERVER_ERROR, "样片库锁异常".to_string()))?;
    guard
        .delete_sample(&id)
        .map_err(|e| err_resp(StatusCode::NOT_FOUND, e))?;
    Ok(Json(json!({ "ok": true })))
}

pub async fn api_samples_sync(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let (synced, total) = {
        let mut guard = state
            .samples
            .lock()
            .map_err(|_| err_resp(StatusCode::INTERNAL_SERVER_ERROR, "样片库锁异常".to_string()))?;
        guard
            .sync_company_catalog()
            .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?
    };

    Ok(Json(json!({
        "ok": true,
        "synced_count": synced,
        "total_count": total,
        "sync_dir": "data/company_samples",
    })))
}

#[derive(Debug, Deserialize)]
pub struct PredictSampleBody {
    pub session_id: String,
    pub boost_new: Option<bool>,
    pub threshold: Option<u32>,
}

pub async fn api_samples_predict(
    State(state): State<Arc<AppState>>,
    Json(req): Json<PredictSampleBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let session_arc = state
        .get_session(&req.session_id)
        .ok_or_else(|| err_resp(StatusCode::NOT_FOUND, "会话不存在".to_string()))?;

    let (boost_new, threshold) = {
        let s = state
            .settings
            .read()
            .map_err(|_| err_resp(StatusCode::INTERNAL_SERVER_ERROR, "配置锁异常".to_string()))?;
        (
            req.boost_new.unwrap_or(s.sample_predict.seasonal_new_boost),
            req.threshold.unwrap_or(s.sample_predict.min_predict_threshold),
        )
    };

    let proxy = tokio::task::spawn_blocking(move || {
        let guard = session_arc
            .lock()
            .map_err(|_| "会话状态锁异常".to_string())?;
        Ok::<_, String>(build_proxy_rgba(&guard.master_image))
    })
    .await
    .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, format!("预测线程异常: {}", e)))?
    .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let (reason, recs) = {
        let guard = state
            .samples
            .lock()
            .map_err(|_| err_resp(StatusCode::INTERNAL_SERVER_ERROR, "样片库锁异常".to_string()))?;
        guard.predict(&proxy, boost_new, threshold)
    };

    Ok(Json(json!({
        "ok": true,
        "reason": reason,
        "recommendations": recs,
    })))
}

// ==================== Settings, Presets, Cache & Backend Test ====================

pub async fn api_settings_get(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let settings = state
        .settings
        .read()
        .map_err(|_| err_resp(StatusCode::INTERNAL_SERVER_ERROR, "配置锁异常".to_string()))?
        .clone();

    let pipelines = json!([
        {
            "id": "qwen_image_2.1_inpaint",
            "name": "AI 移除 (Inpaint)",
            "description": "自动接收 Rust 选区遮罩快照并写入可撤销历史记录",
            "status": "Rust 内置",
            "model": state.config.comfyui.turbo_unet_name,
        },
        {
            "id": "qwen_image_2.1_edit",
            "name": "AI 编辑 (局部/整图重绘)",
            "description": "支持多轮局部语义编辑、双图参考替换与无选区整图自然语言编辑",
            "status": "Rust 内置",
            "model": state.config.comfyui.unet_name,
        }
    ]);

    Ok(Json(json!({
        "ok": true,
        "settings": settings,
        "pipelines": pipelines,
        "engine": state.get_backend().name(),
    })))
}

pub async fn api_settings_put(
    State(state): State<Arc<AppState>>,
    Json(incoming): Json<StudioSettings>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let comfy_url = incoming.backend.comfyui_url.clone();
    let timeout = incoming.backend.inference_timeout_secs.clamp(15, 300);
    let max_undo = incoming.backend.max_undo_steps.clamp(5, 200);

    incoming
        .save(&settings_file_path())
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    {
        let mut guard = state
            .settings
            .write()
            .map_err(|_| err_resp(StatusCode::INTERNAL_SERVER_ERROR, "配置锁异常".to_string()))?;
        *guard = incoming.clone();
    }

    // Hot-reload ComfyUI client & active sessions' undo stack cap
    state.reload_backend(&comfy_url, timeout);
    if let Ok(sessions) = state.sessions.read() {
        for sess in sessions.values() {
            if let Ok(mut g) = sess.lock() {
                g.max_undo_steps = max_undo;
            }
        }
    }

    Ok(Json(json!({
        "ok": true,
        "settings": incoming,
    })))
}

#[derive(Debug, Deserialize)]
pub struct AddPresetBody {
    pub title: String,
    pub category: String,
    pub prompt: String,
}

pub async fn api_presets_list(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let presets = state
        .settings
        .read()
        .map_err(|_| err_resp(StatusCode::INTERNAL_SERVER_ERROR, "配置锁异常".to_string()))?
        .presets
        .clone();
    Ok(Json(json!({ "ok": true, "presets": presets })))
}

pub async fn api_presets_add(
    State(state): State<Arc<AppState>>,
    Json(req): Json<AddPresetBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if req.title.trim().is_empty() || req.prompt.trim().is_empty() {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "预设标题与提示词不能为空".to_string(),
        ));
    }
    let preset = PromptPreset {
        id: format!("preset_{}", &Uuid::new_v4().simple().to_string()[..8]),
        title: req.title.trim().to_string(),
        category: match req.category.trim() {
            "edit" | "color" => req.category.trim().to_string(),
            _ => "remove".to_string(),
        },
        prompt: req.prompt.trim().to_string(),
    };
    let mut guard = state
        .settings
        .write()
        .map_err(|_| err_resp(StatusCode::INTERNAL_SERVER_ERROR, "配置锁异常".to_string()))?;
    guard.presets.push(preset.clone());
    guard
        .save(&settings_file_path())
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    Ok(Json(json!({ "ok": true, "preset": preset })))
}

pub async fn api_presets_delete(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let mut guard = state
        .settings
        .write()
        .map_err(|_| err_resp(StatusCode::INTERNAL_SERVER_ERROR, "配置锁异常".to_string()))?;
    let before = guard.presets.len();
    guard.presets.retain(|p| p.id != id);
    if guard.presets.len() == before {
        return Err(err_resp(StatusCode::NOT_FOUND, "预设不存在".to_string()));
    }
    guard
        .save(&settings_file_path())
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(Json(json!({ "ok": true })))
}

pub async fn api_cache_stats(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let cache_dir = state
        .settings
        .read()
        .map(|s| s.ps_sync.cache_dir.clone())
        .unwrap_or_else(|_| "data/cache".to_string());
    let disk_bytes = dir_size_bytes(std::path::Path::new(&cache_dir));

    let mut mem_bytes = 0u64;
    let mut session_count = 0usize;
    if let Ok(sessions) = state.sessions.read() {
        session_count = sessions.len();
        for sess in sessions.values() {
            if let Ok(g) = sess.lock() {
                mem_bytes = mem_bytes.saturating_add(g.total_cache_bytes() as u64);
            }
        }
    }
    let total = disk_bytes.saturating_add(mem_bytes);
    Ok(Json(json!({
        "ok": true,
        "bytes": total,
        "disk_bytes": disk_bytes,
        "memory_bytes": mem_bytes,
        "formatted": format_bytes(total),
        "path": cache_dir,
        "session_count": session_count,
    })))
}

pub async fn api_cache_clear(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let cache_dir = state
        .settings
        .read()
        .map(|s| s.ps_sync.cache_dir.clone())
        .unwrap_or_else(|_| "data/cache".to_string());
    let freed_disk = clear_dir_contents(std::path::Path::new(&cache_dir));

    let mut freed_mem = 0u64;
    if let Ok(sessions) = state.sessions.read() {
        for sess in sessions.values() {
            if let Ok(mut g) = sess.lock() {
                freed_mem = freed_mem.saturating_add(g.trim_history() as u64);
            }
        }
    }
    let total_freed = freed_disk.saturating_add(freed_mem);
    Ok(Json(json!({
        "ok": true,
        "freed_bytes": total_freed,
        "freed_formatted": format_bytes(total_freed),
    })))
}

pub async fn api_backend_test(
    State(state): State<Arc<AppState>>,
) -> impl IntoResponse {
    let backend = state.get_backend();
    let engine = backend.name();
    let started = Instant::now();
    match backend.health().await {
        Ok(status) => {
            let latency_ms = started.elapsed().as_millis() as u64;
            let gpu_name = status
                .raw
                .get("devices")
                .and_then(|d| d.as_array())
                .and_then(|arr| arr.first())
                .and_then(|dev| dev.get("name"))
                .and_then(|n| n.as_str())
                .unwrap_or("Local GPU")
                .to_string();
            Json(json!({
                "ok": status.sd_ready,
                "engine": engine,
                "latency_ms": latency_ms,
                "gpu_name": gpu_name,
                "raw": status.raw,
            }))
        }
        Err(err) => Json(json!({
            "ok": false,
            "engine": engine,
            "latency_ms": started.elapsed().as_millis() as u64,
            "error": err,
        })),
    }
}

// ==================== Async Task Queue Routes & Background Worker ====================

pub async fn api_queue_list(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let guard = state
        .queue
        .lock()
        .map_err(|_| err_resp(StatusCode::INTERNAL_SERVER_ERROR, "队列锁异常".to_string()))?;
    let (counts, tasks) = guard.snapshot();
    Ok(Json(json!({
        "ok": true,
        "counts": counts,
        "tasks": tasks,
    })))
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum EnqueueRequest {
    Batch { tasks: Vec<QueuedJobSpec> },
    Single(QueuedJobSpec),
}

pub async fn api_queue_enqueue(
    State(state): State<Arc<AppState>>,
    Json(req): Json<EnqueueRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let specs = match req {
        EnqueueRequest::Batch { tasks } => tasks,
        EnqueueRequest::Single(one) => vec![one],
    };
    if specs.is_empty() {
        return Err(err_resp(StatusCode::BAD_REQUEST, "队列任务列表为空".to_string()));
    }

    let mut created = Vec::with_capacity(specs.len());
    {
        let mut guard = state
            .queue
            .lock()
            .map_err(|_| err_resp(StatusCode::INTERNAL_SERVER_ERROR, "队列锁异常".to_string()))?;
        for spec in specs {
            created.push(guard.enqueue(spec));
        }
    }
    // Wake background worker in 0ms (replaces 250ms idle polling delay)
    state.queue_notify.notify_one();

    let first_id = created.first().map(|t| t.id.clone());
    Ok(Json(json!({
        "ok": true,
        "task_id": first_id,
        "tasks": created,
    })))
}

pub async fn api_queue_cancel(
    State(state): State<Arc<AppState>>,
    Path(task_id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let (view, upstream) = {
        let mut guard = state
            .queue
            .lock()
            .map_err(|_| err_resp(StatusCode::INTERNAL_SERVER_ERROR, "队列锁异常".to_string()))?;
        guard
            .cancel(&task_id)
            .ok_or_else(|| err_resp(StatusCode::NOT_FOUND, "队列任务不存在".to_string()))?
    };

    if let Some(up_id) = upstream {
        let _ = state.get_backend().cancel_job(&up_id).await;
    }

    Ok(Json(json!({ "ok": true, "task": view })))
}

pub async fn api_queue_retry(
    State(state): State<Arc<AppState>>,
    Path(task_id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let view = {
        let mut guard = state
            .queue
            .lock()
            .map_err(|_| err_resp(StatusCode::INTERNAL_SERVER_ERROR, "队列锁异常".to_string()))?;
        guard
            .retry(&task_id)
            .ok_or_else(|| err_resp(StatusCode::NOT_FOUND, "队列任务不存在".to_string()))?
    };
    state.queue_notify.notify_one();
    Ok(Json(json!({ "ok": true, "task": view })))
}

pub async fn api_queue_clear(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let cleared = {
        let mut guard = state
            .queue
            .lock()
            .map_err(|_| err_resp(StatusCode::INTERNAL_SERVER_ERROR, "队列锁异常".to_string()))?;
        guard.clear_finished()
    };
    Ok(Json(json!({ "ok": true, "cleared": cleared })))
}

/// Spawns the non-blocking Rust background worker that executes queued AI erase / edit / flatten jobs.
pub fn spawn_queue_worker(state: Arc<AppState>) {
    tokio::spawn(async move {
        loop {
            let notified = state.queue_notify.notified();
            let next_task = {
                state
                    .queue
                    .lock()
                    .ok()
                    .and_then(|mut q| q.claim_next_queued())
            };

            let Some((task_id, spec)) = next_task else {
                let _ = tokio::time::timeout(Duration::from_millis(500), notified).await;
                continue;
            };

            let res = run_single_queued_task(state.clone(), &task_id, spec).await;
            match res {
                Ok(telemetry) => {
                    if let Ok(mut q) = state.queue.lock() {
                        if !q.is_cancelled(&task_id) {
                            q.mark_completed(&task_id, telemetry);
                        }
                    }
                }
                Err(err) => {
                    if let Ok(mut q) = state.queue.lock() {
                        if !q.is_cancelled(&task_id) {
                            q.mark_failed(&task_id, err);
                        }
                    }
                }
            }
        }
    });
}

async fn run_single_queued_task(
    state: Arc<AppState>,
    task_id: &str,
    spec: QueuedJobSpec,
) -> Result<Option<JobTelemetry>, String> {
    // GPU / ComfyUI pipeline branch
    let erase_req = EraseRequest {
        session_id: spec.session_id.clone(),
        mask_base64: spec.mask_base64,
        task_type: spec.task_type,
        protect_foreground: spec.protect_foreground,
        harmonize_pass: spec.harmonize_pass,
        harmonize_prompt: spec.harmonize_prompt,
        core_erode_px: spec.core_erode_px,
        matting_model: spec.matting_model,
        ref_image_base64: spec.ref_image_base64,
        sample_id: spec.sample_id,
        ref_lora_mode: spec.ref_lora_mode,
        mode: spec.mode,
        erase_engine: spec.erase_engine,
        mask_render_mode: spec.mask_render_mode,
        enable_consistency_lora: spec.enable_consistency_lora,
        consistency_weight: spec.consistency_weight,
        enable_noise_mask: spec.enable_noise_mask,
        color_restore_strength: spec.color_restore_strength,
        prompt: spec.prompt,
        context_multiplier: spec.context_multiplier,
        min_crop_size: spec.min_crop_size,
        max_infer_size: spec.max_infer_size,
        feather_px: spec.feather_px,
        feather_mode: spec.feather_mode,
        fill_mask_holes: spec.fill_mask_holes,
        preserve_grain: spec.preserve_grain,
        enable_hd_restore: spec.enable_hd_restore,
        target_output_w: spec.target_output_w,
        target_output_h: spec.target_output_h,
        pre_cropped: spec.pre_cropped,
        erase_weight: spec.erase_weight,
        dilate_px: spec.dilate_px,
        stroke_w: spec.stroke_w,
    };

    if let Ok(mut q) = state.queue.lock() {
        q.update_progress(
            task_id,
            0.06,
            None,
            None,
            Some("预处理与提交至 ComfyUI...".to_string()),
        );
    }

    let upstream_job_id = submit_erase_job(&state, erase_req).await?;
    if let Ok(mut q) = state.queue.lock() {
        q.set_upstream_job(task_id, upstream_job_id.clone());
        q.update_progress(
            task_id,
            0.09,
            None,
            None,
            Some("已入 ComfyUI 队列，等待执行...".to_string()),
        );
    }

    // Poll until completed, failed, or cancelled
    loop {
        if state
            .queue
            .lock()
            .map(|q| q.is_cancelled(task_id))
            .unwrap_or(false)
        {
            let _ = state.get_backend().cancel_job(&upstream_job_id).await;
            return Err("任务已取消".to_string());
        }

        let sd_state = state.get_backend().get_job(&upstream_job_id).await?;
        match sd_state {
            SdJobState::Queued { progress } => {
                if let Ok(mut q) = state.queue.lock() {
                    q.update_progress(
                        task_id,
                        progress.max(0.08),
                        None,
                        None,
                        Some("ComfyUI 排队中...".to_string()),
                    );
                }
            }
            SdJobState::Running {
                progress,
                step,
                total_steps,
                stage,
            } => {
                if let Ok(mut q) = state.queue.lock() {
                    q.update_progress(task_id, progress.max(0.1), step, total_steps, stage);
                }
            }
            SdJobState::Cancelled => {
                return Err("任务已被上游引擎取消".to_string());
            }
            SdJobState::Failed { error } => {
                return Err(error);
            }
            SdJobState::Completed {
                image_bytes,
                fg_mask_bytes,
            } => {
                if let Ok(mut q) = state.queue.lock() {
                    q.update_progress(
                        task_id,
                        0.98,
                        None,
                        None,
                        Some("颜色还原与局部融合...".to_string()),
                    );
                }
                let telemetry =
                    finalize_completed_job(&state, &upstream_job_id, image_bytes, fg_mask_bytes)
                        .await?;
                return Ok(Some(telemetry));
            }
        }
        // Event-driven wakeup via ComfyUI WebSocket Notify (<2ms completion detection, zero wasted 450ms sleep!)
        state
            .get_backend()
            .wait_for_update(&upstream_job_id, Duration::from_millis(350))
            .await;
    }
}

pub fn resolve_ref_bytes(
    state: &AppState,
    sample_id: Option<&str>,
    ref_image_base64: Option<&str>,
) -> Result<Vec<u8>, String> {
    if let Some(sid) = sample_id.map(str::trim).filter(|s| !s.is_empty()) {
        let mut guard = state
            .samples
            .lock()
            .map_err(|_| "样片库锁异常".to_string())?;
        let bytes = guard.read_image_bytes(sid)?;
        let _ = guard.update_sample(sid, None, None, None, None, None, None, true);
        return Ok(bytes);
    }
    if let Some(b64) = ref_image_base64.map(str::trim).filter(|s| !s.is_empty()) {
        let clean = match b64.find("base64,") {
            Some(idx) => &b64[idx + 7..],
            None => b64,
        };
        return BASE64
            .decode(clean.trim())
            .map_err(|e| format!("参考图 Base64 解码失败: {}", e));
    }
    Err("请提供参考样片 (sample_id 或 ref_image_base64)".to_string())
}

// ==================== UXP Client Log Bridge (for debugging Photoshop UXP) ====================

#[derive(Debug, Deserialize)]
pub struct ClientLogBody {
    #[serde(default)]
    pub level: String,
    #[serde(default)]
    pub source: String,
    pub message: String,
    #[serde(default)]
    pub detail: Option<String>,
}

pub async fn api_client_log(Json(req): Json<ClientLogBody>) -> impl IntoResponse {
    let level = if req.level.trim().is_empty() {
        "INFO"
    } else {
        req.level.trim()
    };
    let source = if req.source.trim().is_empty() {
        "uxp-lite"
    } else {
        req.source.trim()
    };
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let line = match req.detail.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(d) => format!("[{}][{}][{}] {} | {}\n", ts, level, source, req.message, d),
        None => format!("[{}][{}][{}] {}\n", ts, level, source, req.message),
    };
    println!("[UXP-LOG] {}", line.trim_end());
    let _ = tokio::fs::create_dir_all("data").await;
    if let Ok(mut f) = tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open("data/uxp-lite.log")
        .await
    {
        use tokio::io::AsyncWriteExt;
        let _ = f.write_all(line.as_bytes()).await;
    }
    Json(json!({ "ok": true }))
}

// ==================== Multi-Client Shared UI Sync (PS Lite <-> Web) ====================

pub async fn api_ui_sync_get(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let current = state
        .ui_sync
        .read()
        .map_err(|_| err_resp(StatusCode::INTERNAL_SERVER_ERROR, "同步配置锁异常".to_string()))?
        .clone();
    Ok(Json(json!({
        "ok": true,
        "state": current
    })))
}

pub async fn api_ui_sync_put(
    State(state): State<Arc<AppState>>,
    Json(patch): Json<Value>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;

    let saved = {
        let mut guard = state
            .ui_sync
            .write()
            .map_err(|_| err_resp(StatusCode::INTERNAL_SERVER_ERROR, "同步配置锁异常".to_string()))?;

        let mut merged = serde_json::to_value(&*guard).unwrap_or_else(|_| json!({}));
        let incoming = patch.get("state").unwrap_or(&patch);
        if let (Some(dst), Some(src)) = (merged.as_object_mut(), incoming.as_object()) {
            for (k, v) in src {
                dst.insert(k.clone(), v.clone());
            }
        }
        let mut next: UiSyncState = serde_json::from_value(merged)
            .map_err(|e| err_resp(StatusCode::BAD_REQUEST, format!("同步配置格式无效: {}", e)))?;
        next.sanitize();
        next.updated_at = next.updated_at.max(now_ms).max(guard.updated_at.saturating_add(1));
        next.save(&ui_sync_file_path())
            .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        *guard = next.clone();
        next
    };

    Ok(Json(json!({
        "ok": true,
        "state": saved
    })))
}

// ==================== Serve PS UXP Plugin UI for Browser Preview (/uxp/*) ====================

pub async fn serve_uxp_root() -> impl IntoResponse {
    serve_dir_asset("ps-uxp-plugin", "index.html").await
}

pub async fn serve_uxp_path(Path(rel): Path<String>) -> impl IntoResponse {
    serve_dir_asset("ps-uxp-plugin", &rel).await
}

pub async fn serve_uxp_lite_root() -> impl IntoResponse {
    serve_dir_asset("ps-uxp-lite", "index.html").await
}

pub async fn serve_uxp_lite_path(Path(rel): Path<String>) -> impl IntoResponse {
    serve_dir_asset("ps-uxp-lite", &rel).await
}

async fn serve_dir_asset(root_dir: &str, rel: &str) -> Response {
    let clean = rel.trim_start_matches('/');
    if clean.contains("..") {
        return (StatusCode::BAD_REQUEST, "Invalid path").into_response();
    }
    let path = PathBuf::from(root_dir).join(if clean.is_empty() { "index.html" } else { clean });
    match tokio::fs::read(&path).await {
        Ok(bytes) => {
            let mime = crate::guess_mime(path.to_str().unwrap_or(""));
            let mut headers = HeaderMap::new();
            headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
            headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
            (StatusCode::OK, headers, bytes).into_response()
        }
        Err(_) => (StatusCode::NOT_FOUND, "UXP asset not found").into_response(),
    }
}
