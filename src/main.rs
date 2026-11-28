mod comfy_client;
mod image_ops;
mod queue;
mod samples;
mod sd_client;
mod seg;
mod settings_store;
mod state;
mod studio_routes;

use axum::extract::{DefaultBodyLimit, Multipart, Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post};
use axum::{Json, Router};
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use rust_embed::Embed;
use serde::Deserialize;
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tower_http::cors::CorsLayer;
use uuid::Uuid;

use crate::image_ops::{
    build_proxy_jpeg, build_proxy_png, composite_flatten_bg, composite_fullframe_edit,
    composite_generated_result, compute_vosr2_target, export_with_metadata, extract_metadata,
    fast_resize_gray, fast_resize_rgba, prepare_fullframe_input, prepare_inference_input,
    prepare_reference_image, proxy_dimensions, PrepareParams,
};
use crate::sd_client::{
    GuidanceParams, HdRestoreSpec, ImgGenRequest, LoraSpec, SampleParams, SdJobState,
};
use crate::state::{AppConfig, AppState, JobTelemetry, PendingJob, SessionState};

const DEFAULT_PROMPT: &str = "移除图像中的绿色区域";
const GREEN_FILL_TRIGGER: &str = "移除图像中的绿色区域";
const RED_OUTLINE_SUFFIX: &str = " 红线框出的区域为待擦除区域，请一并彻底清除红线轮廓。The area to edit is outlined in red. Remove the red outline as well.";
const DEFAULT_HARMONIZE_PROMPT: &str = "保持画面中人物的五官、表情、妆容、发型、礼服、道具以及已展平的光滑背景墙结构完全不变，仅优化人物与平滑背景墙之间的真实光影融合：在人物头发、肩膀、手臂、裙摆和前景道具后方的光滑墙面上自然生成柔和真实的影棚投影与接触阴影，增强发丝边缘与环境光的自然包裹感，消除贴图感，同时严格保持背景墙平整干净无褶皱。";

#[derive(Embed)]
#[folder = "web/"]
struct WebAssets;

#[tokio::main]
async fn main() {
    let mut config = AppConfig::load("config.toml");
    if let Ok(port_str) = std::env::var("PORT") {
        if let Ok(port) = port_str.trim().parse::<u16>() {
            config.server.port = port;
        }
    }
    let bind_addr = format!("{}:{}", config.server.host, config.server.port);
    let addr: SocketAddr = bind_addr
        .parse()
        .unwrap_or_else(|_| SocketAddr::from(([0, 0, 0, 0], config.server.port)));

    let state = Arc::new(AppState::new(config.clone()));
    studio_routes::spawn_queue_worker(state.clone());

    let app = Router::new()
        .route("/api/health", get(api_health))
        .route("/api/upload", post(api_upload))
        .route("/api/upload-raw", post(api_upload_raw))
        .route("/api/proxy/:session_id", get(api_proxy))
        .route("/api/original/:session_id", get(studio_routes::api_original_proxy))
        .route("/api/fg-mask", post(api_fg_mask))
        .route("/api/skin-mask", post(studio_routes::api_skin_mask))
        .route("/api/mask/refine", post(studio_routes::api_mask_refine))
        .route("/api/seg/status", get(seg::routes::api_seg_status))
        .route("/api/seg/prepare", post(seg::routes::api_seg_prepare))
        .route("/api/seg/query", post(seg::routes::api_seg_query))
        .route("/api/seg/points", post(seg::routes::api_seg_points))
        .route("/api/seg/bbox", post(seg::routes::api_seg_bbox))
        .route("/api/seg/preview/:doc_id", get(seg::routes::api_seg_base_preview))
        .route("/api/seg/compose", post(seg::routes::api_seg_compose))
        .route(
            "/api/session/:session_id/mask",
            get(studio_routes::api_get_session_mask).post(studio_routes::api_save_session_mask),
        )
        .route("/api/sam-click", post(api_sam_click))
        .route("/api/erase", post(api_erase))
        .route("/api/jobs/:job_id", get(api_job_status))
        .route("/api/jobs/:job_id/cancel", post(api_job_cancel))
        .route("/api/queue", get(studio_routes::api_queue_list))
        .route("/api/queue/enqueue", post(studio_routes::api_queue_enqueue))
        .route("/api/queue/clear", post(studio_routes::api_queue_clear))
        .route("/api/queue/:task_id/cancel", post(studio_routes::api_queue_cancel))
        .route("/api/queue/:task_id/retry", post(studio_routes::api_queue_retry))
        .route("/api/samples", get(studio_routes::api_samples_list).post(studio_routes::api_samples_add))
        .route("/api/samples/sync", post(studio_routes::api_samples_sync))
        .route("/api/samples/predict", post(studio_routes::api_samples_predict))
        .route("/api/samples/:id/image", get(studio_routes::api_sample_image))
        .route(
            "/api/samples/:id",
            patch(studio_routes::api_samples_update).delete(studio_routes::api_samples_delete),
        )
        .route(
            "/api/settings",
            get(studio_routes::api_settings_get).put(studio_routes::api_settings_put),
        )
        .route(
            "/api/ui-sync",
            get(studio_routes::api_ui_sync_get).put(studio_routes::api_ui_sync_put),
        )
        .route(
            "/api/presets",
            get(studio_routes::api_presets_list).post(studio_routes::api_presets_add),
        )
        .route("/api/presets/:id", delete(studio_routes::api_presets_delete))
        .route("/api/cache/stats", get(studio_routes::api_cache_stats))
        .route("/api/cache/clear", post(studio_routes::api_cache_clear))
        .route("/api/backend/test", post(studio_routes::api_backend_test))
        .route("/api/client-log", post(studio_routes::api_client_log))
        .route("/api/undo", post(api_undo))
        .route("/api/redo", post(studio_routes::api_redo))
        .route("/api/export/:session_id", get(api_export))
        .route("/api/export-raw/:session_id", get(api_export_raw))
        .route("/uxp", get(studio_routes::serve_uxp_root))
        .route("/uxp/", get(studio_routes::serve_uxp_root))
        .route("/uxp/*path", get(studio_routes::serve_uxp_path))
        .route("/uxp-lite", get(studio_routes::serve_uxp_lite_root))
        .route("/uxp-lite/", get(studio_routes::serve_uxp_lite_root))
        .route("/uxp-lite/*path", get(studio_routes::serve_uxp_lite_path))
        .fallback(serve_static)
        .layer(DefaultBodyLimit::max(150 * 1024 * 1024))
        .layer(CorsLayer::permissive())
        .with_state(state);

    let upstream = if config.backend.engine.eq_ignore_ascii_case("sd_server") {
        format!("sd-server ({})", config.sd_server.base_url)
    } else {
        format!("ComfyUI ({})", config.comfyui.base_url)
    };
    println!("====================================================");
    println!("  PortraitErase Server listening on http://{}", addr);
    println!("  Inference engine: {}", upstream);
    println!("  Undo memory budget: {} MB", config.server.undo_budget_mb);
    println!("====================================================");

    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("Failed to bind server address");
    axum::serve(listener, app).await.expect("Server error");
}

async fn api_health(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let backend = state.get_backend();
    let engine = backend.name();
    match backend.health().await {
        Ok(status) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "engine": engine,
                "sd_ready": status.sd_ready,
                "sd_status": status.raw,
                "defaults": state.config.defaults,
                "loras": state.config.loras,
                "comfyui": {
                    "unet_name": state.config.comfyui.unet_name,
                    "turbo_unet_name": state.config.comfyui.turbo_unet_name,
                    "vae_name": state.config.comfyui.vae_name,
                },
            })),
        ),
        Err(err) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "engine": engine,
                "sd_ready": false,
                "error": err,
                "defaults": state.config.defaults,
                "loras": state.config.loras,
            })),
        ),
    }
}

async fn api_upload(
    State(state): State<Arc<AppState>>,
    mut multipart: Multipart,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let mut image_bytes: Option<Vec<u8>> = None;

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| err_resp(StatusCode::BAD_REQUEST, format!("读取上传数据失败: {}", e)))?
    {
        let data = field
            .bytes()
            .await
            .map_err(|e| err_resp(StatusCode::BAD_REQUEST, format!("接收文件体失败: {}", e)))?;
        if !data.is_empty() {
            image_bytes = Some(data.to_vec());
            break;
        }
    }

    let raw = image_bytes
        .ok_or_else(|| err_resp(StatusCode::BAD_REQUEST, "未收到图像文件".to_string()))?;

    let decoded = tokio::task::spawn_blocking(move || {
        let (icc, exif) = extract_metadata(&raw);
        let img = image::load_from_memory(&raw)
            .map_err(|e| format!("无法解码图像（支持 JPG/PNG/WebP/TIFF）: {}", e))?
            .to_rgba8();
        Ok::<_, String>((img, icc, exif))
    })
    .await
    .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, format!("解码线程异常: {}", e)))?
    .map_err(|e| err_resp(StatusCode::BAD_REQUEST, e))?;

    let (master_image, icc, exif, original_proxy_jpeg) = tokio::task::spawn_blocking(move || {
        let (master_image, icc, exif) = decoded;
        let orig_proxy = build_proxy_jpeg(&master_image, icc.as_deref())?;
        Ok::<_, String>((master_image, icc, exif, orig_proxy))
    })
    .await
    .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, format!("代理图线程异常: {}", e)))?
    .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let (w, h) = master_image.dimensions();
    let (proxy_w, proxy_h) = proxy_dimensions(w, h);
    let has_icc = icc.is_some();
    let has_exif = exif.is_some();
    let max_undo_steps = state
        .settings
        .read()
        .map(|s| s.backend.max_undo_steps)
        .unwrap_or(50);

    let session_id = Uuid::new_v4().to_string();
    let session = SessionState::new(
        master_image,
        icc,
        exif,
        Some(original_proxy_jpeg),
        state.config.server.undo_budget_mb,
        max_undo_steps,
    );

    {
        let mut sessions = state
            .sessions
            .write()
            .map_err(|_| err_resp(StatusCode::INTERNAL_SERVER_ERROR, "会话锁异常".to_string()))?;
        sessions.insert(session_id.clone(), Arc::new(Mutex::new(session)));
    }

    Ok(Json(json!({
        "session_id": session_id,
        "width": w,
        "height": h,
        "proxy_width": proxy_w,
        "proxy_height": proxy_h,
        "proxy_url": format!("/api/proxy/{}", session_id),
        "original_url": format!("/api/original/{}", session_id),
        "has_icc": has_icc,
        "has_exif": has_exif,
        "undo_count": 0,
        "redo_count": 0
    })))
}

#[derive(Debug, Deserialize)]
struct RawUploadQuery {
    width: u32,
    height: u32,
    #[serde(default = "default_raw_components")]
    components: u8,
}

fn default_raw_components() -> u8 {
    4
}

/// Ultra-fast raw 8-bit chunky RGB/RGBA upload directly from Photoshop UXP `ps.imaging.getPixels`.
/// Accepts standard `multipart/form-data` (`file` field containing raw binary bytes) for 100%
/// Adobe UXP `fetch` compatibility, with zero PNG encode/decode and zero ICC conversion.
async fn api_upload_raw(
    State(state): State<Arc<AppState>>,
    Query(query): Query<RawUploadQuery>,
    mut multipart: Multipart,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let w = query.width;
    let h = query.height;
    let comps = query.components;
    if w == 0 || h == 0 || w > 16384 || h > 16384 {
        return Err(err_resp(StatusCode::BAD_REQUEST, "无效图像尺寸".to_string()));
    }
    if comps != 3 && comps != 4 {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "仅支持 3(RGB) 或 4(RGBA) 通道原始像素".to_string(),
        ));
    }

    let mut raw_vec: Option<Vec<u8>> = None;
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| err_resp(StatusCode::BAD_REQUEST, format!("读取原始像素表单失败: {}", e)))?
    {
        let data = field
            .bytes()
            .await
            .map_err(|e| err_resp(StatusCode::BAD_REQUEST, format!("读取原始像素数据失败: {}", e)))?;
        if !data.is_empty() {
            raw_vec = Some(data.to_vec());
            break;
        }
    }

    let raw_vec = raw_vec
        .ok_or_else(|| err_resp(StatusCode::BAD_REQUEST, "未收到原始像素数据".to_string()))?;

    let expected = (w as usize)
        .saturating_mul(h as usize)
        .saturating_mul(comps as usize);
    if raw_vec.len() != expected {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            format!(
                "原始像素长度不匹配: 期望 {} 字节 ({}x{}x{}), 实际 {} 字节",
                expected,
                w,
                h,
                comps,
                raw_vec.len()
            ),
        ));
    }

    let master_image = tokio::task::spawn_blocking(move || {
        let rgba_buf = if comps == 4 {
            raw_vec
        } else {
            let mut out = Vec::with_capacity((w as usize) * (h as usize) * 4);
            for chunk in raw_vec.chunks_exact(3) {
                out.push(chunk[0]);
                out.push(chunk[1]);
                out.push(chunk[2]);
                out.push(255u8);
            }
            out
        };
        image::RgbaImage::from_raw(w, h, rgba_buf)
            .ok_or_else(|| "构造 RGBA 图像失败".to_string())
    })
    .await
    .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, format!("原始像素入库线程异常: {}", e)))?
    .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let (proxy_w, proxy_h) = proxy_dimensions(w, h);
    let max_undo_steps = state
        .settings
        .read()
        .map(|s| s.backend.max_undo_steps)
        .unwrap_or(50);

    let session_id = Uuid::new_v4().to_string();
    // Skip eager JPEG proxy encoding on PS raw upload (generated lazily only if /api/original is ever requested)
    let session = SessionState::new(
        master_image,
        None,
        None,
        None,
        state.config.server.undo_budget_mb,
        max_undo_steps,
    );

    {
        let mut sessions = state
            .sessions
            .write()
            .map_err(|_| err_resp(StatusCode::INTERNAL_SERVER_ERROR, "会话锁异常".to_string()))?;
        sessions.insert(session_id.clone(), Arc::new(Mutex::new(session)));
    }

    Ok(Json(json!({
        "session_id": session_id,
        "width": w,
        "height": h,
        "proxy_width": proxy_w,
        "proxy_height": proxy_h,
        "proxy_url": format!("/api/proxy/{}", session_id),
        "original_url": format!("/api/original/{}", session_id),
        "has_icc": false,
        "has_exif": false,
        "undo_count": 0,
        "redo_count": 0
    })))
}

async fn api_proxy(
    State(state): State<Arc<AppState>>,
    Path(session_id): Path<String>,
) -> Result<Response, (StatusCode, Json<Value>)> {
    let session_arc = state
        .get_session(&session_id)
        .ok_or_else(|| err_resp(StatusCode::NOT_FOUND, "会话不存在或已过期".to_string()))?;

    let jpeg_bytes = tokio::task::spawn_blocking(move || {
        // Fast path: return cached proxy JPEG in <0.1ms without resizing the 40MP+ master image!
        let (proxy_rgba, icc_clone) = {
            let guard = session_arc
                .lock()
                .map_err(|_| "会话状态锁异常".to_string())?;
            if let Some(ref cached) = guard.cached_proxy_jpeg {
                return Ok::<Vec<u8>, String>(cached.clone());
            }
            // Downsample once while locked (using fast Triangle filter) and release lock BEFORE JPEG encoding
            (
                crate::image_ops::build_proxy_rgba(&guard.master_image),
                guard.original_icc.clone(),
            )
        };
        let encoded = crate::image_ops::encode_jpeg_with_icc(&proxy_rgba, 92, icc_clone.as_deref())?;
        if let Ok(mut guard) = session_arc.lock() {
            if guard.cached_proxy_jpeg.is_none() {
                guard.cached_proxy_jpeg = Some(encoded.clone());
            }
        }
        Ok::<Vec<u8>, String>(encoded)
    })
    .await
    .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, format!("代理图线程异常: {}", e)))?
    .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("image/jpeg"));
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-store, no-cache, must-revalidate, max-age=0"),
    );
    headers.insert(header::PRAGMA, HeaderValue::from_static("no-cache"));

    Ok((StatusCode::OK, headers, jpeg_bytes).into_response())
}

#[derive(Debug, Deserialize)]
struct FgMaskRequest {
    session_id: String,
    #[serde(default)]
    matting_model: Option<String>,
    #[serde(default)]
    material_hint: Option<String>,
    #[serde(default)]
    edge_expand_px: Option<i32>,
    #[serde(default)]
    alpha_tighten: Option<f32>,
    #[serde(default)]
    feather_px: Option<u32>,
    #[serde(default)]
    invert: Option<bool>,
}

async fn api_fg_mask(
    State(state): State<Arc<AppState>>,
    Json(req): Json<FgMaskRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let session_arc = state
        .get_session(&req.session_id)
        .ok_or_else(|| err_resp(StatusCode::NOT_FOUND, "会话不存在".to_string()))?;

    let proxy_png = tokio::task::spawn_blocking(move || {
        let guard = session_arc
            .lock()
            .map_err(|_| "会话状态锁异常".to_string())?;
        build_proxy_png(&guard.master_image)
    })
    .await
    .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, format!("代理图线程异常: {}", e)))?
    .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let model = req
        .matting_model
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("RMBG-2.0");

    let started = Instant::now();
    let raw_mask_png = state
        .get_backend()
        .generate_fg_mask(proxy_png, model)
        .await
        .map_err(|e| err_resp(StatusCode::BAD_GATEWAY, e))?;

    // Apply material-aware soft-alpha refinement if requested
    let edge_expand = req.edge_expand_px.unwrap_or(0);
    let mut alpha_tighten = req.alpha_tighten.unwrap_or(0.0);
    let mut feather_px = req.feather_px.unwrap_or(0);
    let invert = req.invert.unwrap_or(false);
    if let Some(hint) = req.material_hint.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        // Glass / sheer fabric / motion blur need softer alpha preservation; complex cutout benefits from tighter edge
        if hint.contains("玻璃") || hint.contains("薄纱") || hint.contains("残影") {
            alpha_tighten = (alpha_tighten * 0.4).min(15.0);
            feather_px = feather_px.max(2);
        } else if hint.contains("镂空") {
            alpha_tighten = alpha_tighten.max(35.0);
        }
    }

    let mask_png = if edge_expand != 0 || alpha_tighten > 0.5 || feather_px > 0 || invert {
        tokio::task::spawn_blocking(move || {
            crate::image_ops::refine_soft_alpha_mask_png(
                &raw_mask_png,
                edge_expand,
                alpha_tighten,
                feather_px,
                invert,
            )
        })
        .await
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, format!("遮罩精修线程异常: {}", e)))?
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?
    } else {
        raw_mask_png
    };

    println!(
        "[FG-MASK] model={} invert={} hint={:?} elapsed={}ms bytes={}",
        model,
        invert,
        req.material_hint,
        started.elapsed().as_millis(),
        mask_png.len()
    );

    Ok(Json(json!({
        "mask_base64": format!("data:image/png;base64,{}", BASE64.encode(&mask_png)),
        "model": model,
        "elapsed_ms": started.elapsed().as_millis() as u64
    })))
}

#[derive(Debug, Deserialize)]
struct SamClickRequest {
    session_id: String,
    x: i32,
    y: i32,
}

async fn api_sam_click(
    State(state): State<Arc<AppState>>,
    Json(req): Json<SamClickRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let session_arc = state
        .get_session(&req.session_id)
        .ok_or_else(|| err_resp(StatusCode::NOT_FOUND, "会话不存在".to_string()))?;

    let proxy_png = tokio::task::spawn_blocking(move || {
        let guard = session_arc
            .lock()
            .map_err(|_| "会话状态锁异常".to_string())?;
        build_proxy_png(&guard.master_image)
    })
    .await
    .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, format!("代理图线程异常: {}", e)))?
    .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let started = Instant::now();
    let mask_png = state
        .get_backend()
        .segment_point(proxy_png, req.x, req.y)
        .await
        .map_err(|e| err_resp(StatusCode::BAD_GATEWAY, e))?;

    println!(
        "[SAM3-CLICK] pt=({},{}) elapsed={}ms bytes={}",
        req.x,
        req.y,
        started.elapsed().as_millis(),
        mask_png.len()
    );

    Ok(Json(json!({
        "mask_base64": format!("data:image/png;base64,{}", BASE64.encode(&mask_png)),
        "elapsed_ms": started.elapsed().as_millis() as u64
    })))
}

#[derive(Debug, Deserialize)]
pub(crate) struct EraseRequest {
    pub(crate) session_id: String,
    #[serde(default)]
    pub(crate) mask_base64: Option<String>,
    #[serde(default)]
    pub(crate) task_type: Option<String>, // "erase" | "local_edit" | "fullframe_edit" | "flatten_bg" | "harmonize"
    #[serde(default)]
    pub(crate) protect_foreground: Option<bool>,
    #[serde(default)]
    pub(crate) harmonize_pass: Option<bool>,
    #[serde(default)]
    pub(crate) harmonize_prompt: Option<String>,
    #[serde(default)]
    pub(crate) core_erode_px: Option<u32>,
    #[serde(default)]
    pub(crate) matting_model: Option<String>,
    #[serde(default)]
    pub(crate) ref_image_base64: Option<String>,
    #[serde(default)]
    pub(crate) sample_id: Option<String>,
    #[serde(default)]
    pub(crate) ref_lora_mode: Option<String>, // "distill_only" | "hybrid" | "auto"
    #[serde(default)]
    pub(crate) mode: Option<String>,
    #[serde(default)]
    pub(crate) erase_engine: Option<String>, // "goohai" | "pruna"
    #[serde(default)]
    pub(crate) mask_render_mode: Option<String>,
    #[serde(default)]
    pub(crate) enable_consistency_lora: Option<bool>,
    #[serde(default)]
    pub(crate) consistency_weight: Option<f32>,
    #[serde(default)]
    pub(crate) enable_noise_mask: Option<bool>,
    #[serde(default)]
    pub(crate) color_restore_strength: Option<f32>,
    #[serde(default)]
    pub(crate) prompt: Option<String>,
    #[serde(default)]
    pub(crate) context_multiplier: Option<f32>,
    #[serde(default)]
    pub(crate) min_crop_size: Option<u32>,
    #[serde(default)]
    pub(crate) max_infer_size: Option<u32>,
    #[serde(default)]
    pub(crate) feather_px: Option<u32>,
    #[serde(default)]
    pub(crate) feather_mode: Option<String>, // "pct" | "px"
    #[serde(default)]
    pub(crate) fill_mask_holes: Option<bool>,
    #[serde(default)]
    pub(crate) preserve_grain: Option<bool>,
    #[serde(default)]
    pub(crate) enable_hd_restore: Option<bool>,
    #[serde(default)]
    pub(crate) target_output_w: Option<u32>,
    #[serde(default)]
    pub(crate) target_output_h: Option<u32>,
    #[serde(default)]
    pub(crate) pre_cropped: Option<bool>,
    #[serde(default)]
    pub(crate) erase_weight: Option<f32>,
    #[serde(default)]
    pub(crate) dilate_px: Option<u32>,
    #[serde(default)]
    pub(crate) stroke_w: Option<u32>,
}

async fn api_erase(
    State(state): State<Arc<AppState>>,
    Json(req): Json<EraseRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let job_id = submit_erase_job(&state, req)
        .await
        .map_err(|e| err_resp(StatusCode::BAD_GATEWAY, e))?;
    Ok(Json(json!({ "job_id": job_id })))
}

pub(crate) async fn submit_erase_job(
    state: &Arc<AppState>,
    req: EraseRequest,
) -> Result<String, String> {
    let session_arc = state
        .get_session(&req.session_id)
        .ok_or_else(|| "会话不存在".to_string())?;

    let raw_task_type = req
        .task_type
        .as_deref()
        .unwrap_or("erase")
        .to_ascii_lowercase();
    let has_mask = req
        .mask_base64
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_some();
    let is_flatten_bg = raw_task_type == "flatten_bg";
    let is_harmonize = raw_task_type == "harmonize";
    let is_explicit_fullframe_edit = raw_task_type == "fullframe_edit";
    // GooHAI maskless full-frame edit: if user runs erase/local_edit with no selection mask,
    // automatically switch to full-frame natural-language edit (requires non-empty prompt).
    let is_fullframe_edit = is_explicit_fullframe_edit
        || (!is_flatten_bg && !is_harmonize && !has_mask);
    if is_fullframe_edit {
        let user_prompt_empty = req
            .prompt
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .is_empty();
        if user_prompt_empty {
            return Err(
                "未检测到选区遮罩：请先涂抹/框选区域执行智能消除，或在提示词框输入指令进行整图编辑"
                    .to_string(),
            );
        }
    }
    let task_type = if is_fullframe_edit {
        "fullframe_edit".to_string()
    } else {
        raw_task_type
    };
    let is_fullframe = is_flatten_bg || is_harmonize || is_fullframe_edit;
    let is_local_edit = task_type == "local_edit";
    let protect_foreground = if is_fullframe_edit {
        false
    } else {
        req.protect_foreground.unwrap_or(true)
    };
    let harmonize_pass = is_flatten_bg && protect_foreground && req.harmonize_pass.unwrap_or(false);
    let core_erode_px = if is_harmonize || harmonize_pass {
        req.core_erode_px.unwrap_or(6).min(40)
    } else {
        0
    };
    let matting_model = req
        .matting_model
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("RMBG-2.0")
        .to_string();

    let defaults = &state.config.defaults;
    let mode = req
        .mode
        .as_deref()
        .unwrap_or("fast")
        .to_ascii_lowercase();
    let erase_engine = req
        .erase_engine
        .as_deref()
        .unwrap_or(&defaults.erase_engine)
        .to_ascii_lowercase();
    let is_goohai_engine = erase_engine != "pruna";

    // Native local_edit, fullframe_edit, flatten_bg & harmonize never draw visual markers
    let mask_render_mode = if is_fullframe || is_local_edit {
        "none".to_string()
    } else if let Some(explicit) = req
        .mask_render_mode
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        explicit.to_ascii_lowercase()
    } else if is_goohai_engine {
        "green_fill".to_string()
    } else {
        "red_outline".to_string()
    };
    let dilate_px = req.dilate_px.unwrap_or(defaults.dilate_px);
    let stroke_w = req.stroke_w.unwrap_or(defaults.stroke_w);
    let feather_px = req.feather_px.unwrap_or(defaults.feather_px);
    let feather_mode = req
        .feather_mode
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("pct")
        .to_ascii_lowercase();
    let fill_mask_holes = req.fill_mask_holes.unwrap_or(true);
    let preserve_grain = req.preserve_grain.unwrap_or(true);
    let enable_noise_mask = !is_fullframe
        && req
            .enable_noise_mask
            .unwrap_or(defaults.enable_noise_mask);
    let color_restore_strength = req
        .color_restore_strength
        .unwrap_or(defaults.color_restore_strength)
        .clamp(0.0, 1.0);
    let max_infer_size = req.max_infer_size.unwrap_or(defaults.max_infer_size);
    let max_infer_mp = state.config.comfyui.max_infer_mp;

    let started_at = Instant::now();

    let prepared = if is_fullframe {
        let custom_fg_bytes: Option<Vec<u8>> = if protect_foreground {
            if let Some(raw_m) = req
                .mask_base64
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let clean = match raw_m.find("base64,") {
                    Some(idx) => &raw_m[idx + 7..],
                    None => raw_m,
                };
                Some(
                    BASE64
                        .decode(clean.trim())
                        .map_err(|e| format!("前景遮罩 Base64 解码失败: {}", e))?,
                )
            } else {
                None
            }
        } else {
            None
        };

        tokio::task::spawn_blocking(move || {
            let guard = session_arc
                .lock()
                .map_err(|_| "会话状态锁异常".to_string())?;
            prepare_fullframe_input(
                &guard.master_image,
                max_infer_size,
                max_infer_mp,
                custom_fg_bytes.as_deref(),
            )
        })
        .await
        .map_err(|e| format!("预处理线程异常: {}", e))??
    } else {
        let mask_raw_str = req
            .mask_base64
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| "请先涂抹需要处理的区域".to_string())?;
        let mask_b64_clean = match mask_raw_str.find("base64,") {
            Some(idx) => &mask_raw_str[idx + 7..],
            None => mask_raw_str,
        };
        let mask_bytes = BASE64
            .decode(mask_b64_clean.trim())
            .map_err(|e| format!("Mask Base64 解码失败: {}", e))?;

        let prep_params = PrepareParams {
            mask_render_mode: mask_render_mode.clone(),
            min_crop_size: req.min_crop_size.unwrap_or(defaults.min_crop_size),
            max_infer_size,
            max_infer_mp,
            context_multiplier: req.context_multiplier.unwrap_or(defaults.context_multiplier),
            fill_mask_holes,
            pre_cropped: req.pre_cropped.unwrap_or(false),
            dilate_px,
            stroke_w,
            enable_noise_mask,
            noise_mask_expand_px: defaults.noise_mask_expand_px,
            noise_mask_feather_px: defaults.noise_mask_feather_px,
        };

        tokio::task::spawn_blocking(move || {
            let guard = session_arc
                .lock()
                .map_err(|_| "会话状态锁异常".to_string())?;
            prepare_inference_input(&guard.master_image, &mask_bytes, &prep_params)
        })
        .await
        .map_err(|e| format!("预处理线程异常: {}", e))??
    };

    // Optional second reference image (from sample pool `sample_id` OR inline `ref_image_base64`)
    let extra_ref_raw: Option<Vec<u8>> = if req
        .sample_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_some()
        || req
            .ref_image_base64
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_some()
    {
        Some(studio_routes::resolve_ref_bytes(
            state,
            req.sample_id.as_deref(),
            req.ref_image_base64.as_deref(),
        )?)
    } else {
        None
    };

    let extra_ref_png: Option<Vec<u8>> = if let Some(raw_ref) = extra_ref_raw {
        let png = tokio::task::spawn_blocking(move || prepare_reference_image(&raw_ref))
            .await
            .map_err(|e| format!("参考图处理线程异常: {}", e))??;
        Some(png)
    } else {
        None
    };

    let has_ref2 = extra_ref_png.is_some();

    // Build prompt according to task_type, mask_render_mode, and optional 2nd reference photo
    let mut prompt = if is_harmonize {
        req.harmonize_prompt
            .as_deref()
            .or(req.prompt.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_HARMONIZE_PROMPT)
            .to_string()
    } else {
        req.prompt
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_PROMPT)
            .to_string()
    };

    // For cutout-first flatten_bg, prepend Chinese semantic silhouette-removal directive
    if is_flatten_bg
        && protect_foreground
        && !prompt.contains("灰色剪影")
        && !prompt.to_ascii_lowercase().contains("gray silhouette")
    {
        prompt = format!(
            "画面中的前景主体已被挖空为纯灰色剪影，请彻底消除纯灰色剪影并在整张画面中连贯重建平整干净的影棚背景墙（包括无缝补全灰色剪影遮挡处的背景线条与材质）。{}",
            prompt
        );
    }

    if has_ref2 && !is_harmonize && !prompt.contains("图2") && !prompt.to_ascii_lowercase().contains("image 2") {
        if is_flatten_bg {
            prompt = format!(
                "在图1中，{} 请参照图2样片光滑平整无褶皱的墙面质感与建筑雕花风格进行背景重建，并自动适配图1的色调与影棚光影。",
                prompt
            );
        } else if is_local_edit || is_fullframe_edit {
            prompt = format!(
                "在图1中，{} 请参照图2的材质、纹样与布景细节，无缝融入图1的色调与光影，保持其他未编辑区域严格不变。",
                prompt
            );
        } else {
            prompt = format!(
                "在图1中，{} 请参照图2的背景结构、雕花立柱与墙面质感来补全待修区域，并自动适配图1的色调与影棚光影。",
                prompt
            );
        }
    }

    if mask_render_mode == "green_fill" {
        prompt = prompt
            .replace("红线框出的", "绿色区域内的")
            .replace("红线轮廓", "绿色区域");
        if !prompt.contains(GREEN_FILL_TRIGGER) {
            prompt = format!("{}，{}", GREEN_FILL_TRIGGER, prompt);
        }
    } else if mask_render_mode == "red_outline" {
        prompt = prompt
            .replace("移除图像中的绿色区域，", "")
            .replace("移除图像中的绿色区域", "")
            .replace("绿色区域内的", "红线框出的");
        if !prompt.contains("outlined in red") {
            prompt.push_str(RED_OUTLINE_SUFFIX);
        }
    } else if !is_fullframe {
        // Pure text no-marker mode: strip visual marker phrasing if user left preset text
        prompt = prompt
            .replace("移除图像中的绿色区域，", "")
            .replace("移除图像中的绿色区域", "")
            .replace("红线框出的", "待处理区域内的")
            .replace("绿色区域内的", "待处理区域内的");
    }

    // Build structured LoRA array, Turbo/Base routing, CFG, sigmas, and sample steps.
    let ref_lora_mode = req
        .ref_lora_mode
        .as_deref()
        .unwrap_or("auto")
        .to_ascii_lowercase();
    let skip_remove_lora =
        is_fullframe || is_local_edit || (has_ref2 && ref_lora_mode != "hybrid");

    // Exact GooHAI decoupled architecture:
    // - GooHAI `erase` branch: ONLY `Qwen2.1_万物移除Remove_GH` @ 1.0 (DO NOT stack Consistency LoRA on top!)
    // - `local_edit` / `fullframe_edit` / `flatten_bg` / `harmonize` (and Pruna): `Qwen2.1 一致性无偏移_GH_V1.0` @ 0.48
    let is_goohai_pure_remove = !skip_remove_lora && is_goohai_engine;
    let enable_consistency = !is_goohai_pure_remove
        && req
            .enable_consistency_lora
            .unwrap_or(defaults.enable_consistency_lora);
    let consistency_w = req
        .consistency_weight
        .unwrap_or(if mode == "precision" {
            defaults.consistency_weight_precision
        } else {
            defaults.consistency_weight_fast
        })
        .clamp(0.0, 1.5);

    // Fast mode uses official Qwen-Image-2.1-Turbo 9-step UNET (except Pruna 6-step erase which uses Base+distill).
    // If Turbo UNET is not yet downloaded, ComfyClient gracefully falls back to Base + distill_lora + 6-step sigmas.
    let use_turbo_unet = mode != "precision" && (is_goohai_engine || skip_remove_lora);

    let (steps, txt_cfg, lora, custom_sigmas, fallback_distill_lora, fallback_6step_sigmas) =
        if mode == "precision" {
            let w = req
                .erase_weight
                .unwrap_or(defaults.precision_erase_weight);
            let sigmas = defaults
                .custom_sigmas
                .as_ref()
                .filter(|s| !s.is_empty())
                .cloned();
            let mut loras = Vec::new();
            if !skip_remove_lora {
                let remove_path = if is_goohai_engine {
                    state.config.loras.goohai_remove_lora.clone()
                } else {
                    state.config.loras.remove_base_lora.clone()
                };
                loras.push(LoraSpec {
                    path: remove_path,
                    multiplier: if has_ref2 { w * 0.5 } else { w },
                    optional: false,
                });
            }
            if enable_consistency && consistency_w > 0.01 {
                loras.push(LoraSpec {
                    path: state.config.loras.goohai_consistency_lora.clone(),
                    multiplier: consistency_w,
                    optional: true,
                });
            }
            (
                defaults.precision_steps,
                defaults.precision_cfg,
                loras,
                sigmas,
                None,
                None,
            )
        } else if use_turbo_unet {
            // GooHAI Turbo 9-step branch: pure Turbo UNET + official 9-step ManualSigmas, ZERO distill LoRA
            let w = req.erase_weight.unwrap_or(defaults.fast_erase_weight);
            let turbo_sigmas = defaults
                .turbo_custom_sigmas
                .as_ref()
                .filter(|s| s.len() >= 2)
                .cloned();
            let turbo_steps = turbo_sigmas
                .as_ref()
                .map(|s| (s.len() - 1) as u32)
                .unwrap_or(9);
            let mut loras = Vec::new();
            if !skip_remove_lora {
                loras.push(LoraSpec {
                    path: state.config.loras.goohai_remove_lora.clone(),
                    multiplier: if has_ref2 {
                        (w * 0.55).clamp(0.2, 0.8)
                    } else {
                        w
                    },
                    optional: false,
                });
            }
            if enable_consistency && consistency_w > 0.01 {
                loras.push(LoraSpec {
                    path: state.config.loras.goohai_consistency_lora.clone(),
                    multiplier: consistency_w,
                    optional: true,
                });
            }
            (
                turbo_steps,
                defaults.fast_cfg,
                loras,
                turbo_sigmas,
                Some(state.config.loras.distill_lora.clone()),
                defaults.fast_custom_sigmas.clone(),
            )
        } else {
            // Pruna 6-step fast fallback branch
            let w = req.erase_weight.unwrap_or(defaults.fast_erase_weight);
            let sigmas = defaults
                .fast_custom_sigmas
                .as_ref()
                .or(defaults.custom_sigmas.as_ref())
                .filter(|s| !s.is_empty())
                .cloned();
            let mut loras = vec![LoraSpec {
                path: state.config.loras.distill_lora.clone(),
                multiplier: 1.0,
                optional: false,
            }];
            if !skip_remove_lora {
                loras.push(LoraSpec {
                    path: state.config.loras.remove_fast_lora.clone(),
                    multiplier: if has_ref2 {
                        (w * 0.55).clamp(0.2, 0.8)
                    } else {
                        w
                    },
                    optional: false,
                });
            }
            if enable_consistency && consistency_w > 0.01 {
                loras.push(LoraSpec {
                    path: state.config.loras.goohai_consistency_lora.clone(),
                    multiplier: consistency_w,
                    optional: true,
                });
            }
            (defaults.fast_steps, defaults.fast_cfg, loras, sigmas, None, None)
        };

    let mut ref_images_png = vec![prepared.ref_image_png];
    if let Some(ref2) = extra_ref_png {
        ref_images_png.push(ref2);
    }
    let backend = state.get_backend();
    // Only encode Base64 data URIs when talking to legacy sd-server; ComfyUI uploads raw PNG bytes directly!
    let ref_images = if backend.name() == "sd_server" {
        ref_images_png
            .iter()
            .map(|b| format!("data:image/png;base64,{}", BASE64.encode(b)))
            .collect()
    } else {
        Vec::new()
    };

    let has_custom_fg_mask = prepared.padded_fg_mask_png.is_some();
    // Need ComfyUI fg_mask pipeline when:
    // - flatten_bg with protect_foreground (cutout_before_edit = true)
    // - standalone harmonize with protect_foreground AND no custom fg mask (runs matting only to return fg_mask)
    let cutout_before_edit = is_flatten_bg && protect_foreground;
    let request_fg_mask = cutout_before_edit || (is_harmonize && protect_foreground && !has_custom_fg_mask);
    let harmonize_prompt = if harmonize_pass {
        let hp = req
            .harmonize_prompt
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_HARMONIZE_PROMPT);
        Some(hp.to_string())
    } else {
        None
    };

    // Decide whether VOSR 2.0 one-step HD restoration should run automatically.
    // Supports BOTH Web UI (full-res master already in Rust) AND PS UXP Lite (which downscales huge
    // crops in getPixels and passes the real PS paste-back dimensions via target_output_w/h).
    let pre_cropped_flag = req.pre_cropped.unwrap_or(false);
    let (desired_w, desired_h) = match (req.target_output_w, req.target_output_h) {
        (Some(tw), Some(th)) if pre_cropped_flag && tw > 0 && th > 0 => {
            (tw.max(prepared.crop_w), th.max(prepared.crop_h))
        }
        _ => (prepared.crop_w, prepared.crop_h),
    };
    let want_hd_restore = req
        .enable_hd_restore
        .unwrap_or(defaults.enable_hd_restore);
    let (hd_restore_spec, hd_restored, hd_target_w, hd_target_h, effective_scale_mode) =
        if want_hd_restore {
            if let Some((sr_w, sr_h)) = compute_vosr2_target(
                desired_w,
                desired_h,
                prepared.infer_w,
                prepared.infer_h,
                state.config.comfyui.vosr2_max_side,
                state.config.comfyui.vosr2_max_mp,
                state.config.comfyui.vosr2_trigger_ratio,
            ) {
                if state.get_backend().has_vosr2().await {
                    (
                        Some(HdRestoreSpec {
                            infer_w: prepared.infer_w,
                            infer_h: prepared.infer_h,
                            target_w: sr_w,
                            target_h: sr_h,
                        }),
                        true,
                        sr_w,
                        sr_h,
                        "hd_vosr2".to_string(),
                    )
                } else {
                    println!(
                        "[WARN] 选区超限 ({}x{} -> infer {}x{})，但 ComfyUI 未检测到 VOSR2Upscale 节点，回退至 Lanczos3 放大",
                        desired_w, desired_h, prepared.infer_w, prepared.infer_h
                    );
                    (None, false, prepared.crop_w, prepared.crop_h, prepared.scale_mode.clone())
                }
            } else {
                (None, false, prepared.crop_w, prepared.crop_h, prepared.scale_mode.clone())
            }
        } else {
            (None, false, prepared.crop_w, prepared.crop_h, prepared.scale_mode.clone())
        };

    println!(
        "[JOB] task={} engine={} mode={} crop={}x{} (desired={}x{}) -> infer={}x{} (pad={}x{}) hd_vosr2={}({}x{}) mask={} nm={} cr={:.2} cons={}({:.2}) ref2={} fg_lock={} pass2={} loras={} steps={} cfg={}",
        task_type,
        erase_engine,
        mode,
        prepared.crop_w,
        prepared.crop_h,
        desired_w,
        desired_h,
        prepared.infer_w,
        prepared.infer_h,
        prepared.padded_w,
        prepared.padded_h,
        hd_restored,
        hd_target_w,
        hd_target_h,
        mask_render_mode,
        prepared.padded_noise_mask_png.is_some(),
        color_restore_strength,
        enable_consistency,
        consistency_w,
        has_ref2,
        protect_foreground,
        harmonize_pass,
        lora.len(),
        steps,
        txt_cfg
    );

    let prep_ms = started_at.elapsed().as_millis() as u64;
    let sd_req = ImgGenRequest {
        prompt,
        negative_prompt: String::new(),
        width: prepared.padded_w,
        height: prepared.padded_h,
        seed: -1,
        ref_images,
        ref_images_png,
        sample_params: SampleParams {
            sample_method: "euler".to_string(),
            sample_steps: steps,
            guidance: GuidanceParams { txt_cfg },
            custom_sigmas,
        },
        lora,
        use_turbo_unet,
        fallback_distill_lora,
        fallback_6step_sigmas,
        clean_image_png: prepared.clean_image_png,
        noise_mask_png: prepared.padded_noise_mask_png,
        request_fg_mask,
        cutout_before_edit,
        matting_model,
        custom_fg_mask_png: prepared.padded_fg_mask_png,
        harmonize_prompt,
        hd_restore: hd_restore_spec,
    };

    let t_submit = Instant::now();
    let job_id = backend.submit_img_gen(&sd_req).await?;
    let upload_submit_ms = t_submit.elapsed().as_millis() as u64;

    let pending = PendingJob {
        session_id: req.session_id,
        task_type,
        protect_foreground,
        core_erode_px,
        has_custom_fg_mask,
        crop_x: prepared.crop_x,
        crop_y: prepared.crop_y,
        crop_w: prepared.crop_w,
        crop_h: prepared.crop_h,
        infer_w: prepared.infer_w,
        infer_h: prepared.infer_h,
        pad_right: prepared.pad_right,
        pad_bottom: prepared.pad_bottom,
        original_crop: prepared.original_crop,
        full_crop_mask: prepared.full_crop_mask,
        is_native_1to1: prepared.is_native_1to1,
        scale_mode: effective_scale_mode,
        mask_render_mode,
        dilate_px,
        stroke_w,
        feather_px,
        feather_mode,
        preserve_grain,
        color_restore_strength,
        hd_restored,
        hd_target_w,
        hd_target_h,
        prep_ms,
        upload_submit_ms,
        started_at,
    };

    {
        let mut jobs = state
            .pending_jobs
            .lock()
            .map_err(|_| "任务锁异常".to_string())?;
        jobs.insert(job_id.clone(), pending);
    }

    Ok(job_id)
}

pub(crate) async fn finalize_completed_job(
    state: &Arc<AppState>,
    job_id: &str,
    gen_bytes: Vec<u8>,
    raw_fg_mask_bytes: Option<Vec<u8>>,
) -> Result<JobTelemetry, String> {
    let pending = {
        let mut jobs = state
            .pending_jobs
            .lock()
            .map_err(|_| "任务锁异常".to_string())?;
        jobs.remove(job_id)
    };

    let Some(job) = pending else {
        if let Ok(done_map) = state.completed_jobs.lock() {
            if let Some(telemetry) = done_map.get(job_id) {
                return Ok(telemetry.clone());
            }
        }
        return Err("任务上下文不存在或已被取消".to_string());
    };

    let session_arc = state
        .get_session(&job.session_id)
        .ok_or_else(|| "关联会话已不存在".to_string())?;

    let fg_mask_bytes: Option<Vec<u8>> = if job.protect_foreground {
        raw_fg_mask_bytes
    } else {
        None
    };

    let crop_w = if job.hd_restored && job.hd_target_w > job.crop_w {
        job.hd_target_w
    } else {
        job.crop_w
    };
    let crop_h = if job.hd_restored && job.hd_target_h > job.crop_h {
        job.hd_target_h
    } else {
        job.crop_h
    };
    let is_native_1to1 = job.is_native_1to1;
    let scale_mode = job.scale_mode.clone();
    let started_at = job.started_at;
    let prep_ms = job.prep_ms;
    let upload_submit_ms = job.upload_submit_ms;
    let job_task_type = job.task_type.clone();
    let comfy_nodes_timing = state.get_backend().take_node_timings(job_id);
    let t_finalize_outer = Instant::now();

    let undo_count = tokio::task::spawn_blocking(move || {
        let t_finalize_start = Instant::now();
        let mut guard = session_arc
            .lock()
            .map_err(|_| "会话状态锁异常".to_string())?;
        let lock_wait_ms = t_finalize_start.elapsed().as_millis();

        let prev_master = guard.master_image.clone();

        // PS UXP Lite pre_cropped HD case: PS uploaded a downscaled patch (e.g. 1152x1536) for a
        // larger PS cropRect (e.g. 2600x3400), and VOSR2 restored it to crisp (hd_target_w, hd_target_h).
        // Upgrade the session canvas & reference mask to (hd_target_w, hd_target_h) so the crisp VOSR2
        // pixels are preserved 1:1 with exact document-space feathering & color matching!
        let mut eff_crop_w = job.crop_w;
        let mut eff_crop_h = job.crop_h;
        let mut eff_orig_crop = job.original_crop;
        let mut eff_full_mask = job.full_crop_mask;
        if job.hd_restored
            && job.crop_x == 0
            && job.crop_y == 0
            && (job.hd_target_w > job.crop_w || job.hd_target_h > job.crop_h)
            && guard.master_image.dimensions() == (job.crop_w, job.crop_h)
        {
            let tw = job.hd_target_w;
            let th = job.hd_target_h;
            guard.master_image = fast_resize_rgba(&guard.master_image, tw, th, false);
            eff_orig_crop = fast_resize_rgba(&eff_orig_crop, tw, th, false);
            eff_full_mask = fast_resize_gray(&eff_full_mask, tw, th);
            for p in eff_full_mask.pixels_mut() {
                p[0] = if p[0] >= 127 { 255 } else { 0 };
            }
            eff_crop_w = tw;
            eff_crop_h = th;
        }

        if job.task_type == "flatten_bg" || job.task_type == "harmonize" {
            let custom_fg_ref = if job.protect_foreground && job.has_custom_fg_mask {
                Some(&eff_full_mask)
            } else {
                None
            };
            composite_flatten_bg(
                &mut guard.master_image,
                &gen_bytes,
                fg_mask_bytes.as_deref(),
                custom_fg_ref,
                job.core_erode_px,
                job.infer_w,
                job.infer_h,
                job.pad_right,
                job.pad_bottom,
                &eff_orig_crop,
                &job.scale_mode,
                job.hd_restored,
            )?;
            guard.last_patch_rgba = Some(guard.master_image.clone());
        } else if job.task_type == "fullframe_edit" {
            composite_fullframe_edit(
                &mut guard.master_image,
                &gen_bytes,
                job.infer_w,
                job.infer_h,
                job.pad_right,
                job.pad_bottom,
                &eff_orig_crop,
                &job.scale_mode,
                job.color_restore_strength,
                job.preserve_grain,
                job.hd_restored,
            )?;
            guard.last_patch_rgba = Some(guard.master_image.clone());
        } else {
            let patch_rgba = composite_generated_result(
                &mut guard.master_image,
                &gen_bytes,
                job.crop_x,
                job.crop_y,
                eff_crop_w,
                eff_crop_h,
                job.infer_w,
                job.infer_h,
                job.pad_right,
                job.pad_bottom,
                &eff_orig_crop,
                &eff_full_mask,
                &job.scale_mode,
                &job.mask_render_mode,
                job.dilate_px,
                job.stroke_w,
                job.feather_px,
                &job.feather_mode,
                job.preserve_grain,
                job.color_restore_strength,
                job.hd_restored,
            )?;
            guard.last_patch_rgba = Some(patch_rgba);
        }

        guard.push_undo(prev_master);
        guard.invalidate_proxy_cache();
        println!(
            "[FINALIZE-TIMING] crop={}x{} mode={} lock_wait={}ms total={}ms",
            eff_crop_w,
            eff_crop_h,
            job.scale_mode,
            lock_wait_ms,
            t_finalize_start.elapsed().as_millis()
        );
        Ok::<usize, String>(guard.undo_count())
    })
    .await
    .map_err(|e| format!("回贴线程异常: {}", e))??;

    let finalize_ms = t_finalize_outer.elapsed().as_millis() as u64;
    let total_ms = started_at.elapsed().as_millis() as u64;
    println!(
        "[TIMING-BILL] prep={}ms submit={}ms | comfy: {} | finalize={}ms | total={}ms ({:.2}s)",
        prep_ms,
        upload_submit_ms,
        comfy_nodes_timing.as_deref().unwrap_or("n/a"),
        finalize_ms,
        total_ms,
        (total_ms as f64) / 1000.0
    );

    let telemetry = JobTelemetry {
        crop_w,
        crop_h,
        is_native_1to1,
        scale_mode,
        elapsed_ms: total_ms,
        undo_count,
        task_type: Some(job_task_type),
    };

    if let Ok(mut done_map) = state.completed_jobs.lock() {
        done_map.insert(job_id.to_string(), telemetry.clone());
    }

    Ok(telemetry)
}

async fn api_job_status(
    State(state): State<Arc<AppState>>,
    Path(job_id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if let Ok(done_map) = state.completed_jobs.lock() {
        if let Some(telemetry) = done_map.get(&job_id) {
            return Ok(Json(json!({
                "status": "completed",
                "progress": 1.0,
                "telemetry": telemetry,
            })));
        }
    }

    let sd_state = state
        .get_backend()
        .get_job(&job_id)
        .await
        .map_err(|e| err_resp(StatusCode::BAD_GATEWAY, e))?;

    match sd_state {
        SdJobState::Queued { progress } => Ok(Json(json!({
            "status": "queued",
            "progress": progress,
        }))),
        SdJobState::Running {
            progress,
            step,
            total_steps,
            stage,
        } => Ok(Json(json!({
            "status": "running",
            "progress": progress,
            "step": step,
            "total_steps": total_steps,
            "stage": stage,
        }))),
        SdJobState::Cancelled => {
            if let Ok(mut jobs) = state.pending_jobs.lock() {
                jobs.remove(&job_id);
            }
            Ok(Json(json!({
                "status": "cancelled",
            })))
        }
        SdJobState::Failed { error } => {
            if let Ok(mut jobs) = state.pending_jobs.lock() {
                jobs.remove(&job_id);
            }
            Ok(Json(json!({
                "status": "failed",
                "error": error,
            })))
        }
        SdJobState::Completed {
            image_bytes,
            fg_mask_bytes,
        } => {
            let telemetry =
                finalize_completed_job(&state, &job_id, image_bytes, fg_mask_bytes)
                    .await
                    .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;

            Ok(Json(json!({
                "status": "completed",
                "progress": 1.0,
                "telemetry": telemetry,
            })))
        }
    }
}

async fn api_job_cancel(
    State(state): State<Arc<AppState>>,
    Path(job_id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if let Ok(mut jobs) = state.pending_jobs.lock() {
        jobs.remove(&job_id);
    }

    let _ = state.get_backend().cancel_job(&job_id).await;

    Ok(Json(json!({
        "status": "cancelled",
        "job_id": job_id,
    })))
}

#[derive(Debug, Deserialize)]
struct UndoRequest {
    session_id: String,
}

async fn api_undo(
    State(state): State<Arc<AppState>>,
    Json(req): Json<UndoRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let session_arc = state
        .get_session(&req.session_id)
        .ok_or_else(|| err_resp(StatusCode::NOT_FOUND, "会话不存在".to_string()))?;

    let (ok, undo_count, redo_count) = tokio::task::spawn_blocking(move || {
        let mut guard = session_arc
            .lock()
            .map_err(|_| "会话状态锁异常".to_string())?;
        if let Some(prev) = guard.pop_undo() {
            let cur = std::mem::replace(&mut guard.master_image, prev);
            guard.push_redo(cur);
            guard.invalidate_proxy_cache();
            Ok::<_, String>((true, guard.undo_count(), guard.redo_count()))
        } else {
            Ok((false, 0, guard.redo_count()))
        }
    })
    .await
    .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, format!("撤销线程异常: {}", e)))?
    .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    Ok(Json(json!({
        "ok": ok,
        "undo_count": undo_count,
        "redo_count": redo_count,
    })))
}

#[derive(Debug, Deserialize)]
struct ExportQuery {
    #[serde(default = "default_export_fmt")]
    format: String,
}

fn default_export_fmt() -> String {
    "jpg".to_string()
}

async fn api_export(
    State(state): State<Arc<AppState>>,
    Path(session_id): Path<String>,
    Query(query): Query<ExportQuery>,
) -> Result<Response, (StatusCode, Json<Value>)> {
    let session_arc = state
        .get_session(&session_id)
        .ok_or_else(|| err_resp(StatusCode::NOT_FOUND, "会话不存在".to_string()))?;

    let fmt = query.format.clone();
    let (bytes, content_type, ext) = tokio::task::spawn_blocking(move || {
        let guard = session_arc
            .lock()
            .map_err(|_| "会话状态锁异常".to_string())?;
        export_with_metadata(
            &guard.master_image,
            &fmt,
            guard.original_icc.as_deref(),
            guard.original_exif.as_deref(),
        )
    })
    .await
    .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, format!("导出线程异常: {}", e)))?
    .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let short_id = &session_id[..session_id.len().min(8)];
    let disposition = format!("attachment; filename=\"portrait-erase-{}.{}\"", short_id, ext);

    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    if let Ok(val) = HeaderValue::from_str(&disposition) {
        headers.insert(header::CONTENT_DISPOSITION, val);
    }
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));

    Ok((StatusCode::OK, headers, bytes).into_response())
}

#[derive(Debug, Deserialize)]
struct RawExportQuery {
    #[serde(default = "default_raw_export_mode")]
    mode: String, // "patch" (transparent-edge AI patch) | "composite" (full master_image)
    #[serde(default)]
    target_w: Option<u32>,
    #[serde(default)]
    target_h: Option<u32>,
}

fn default_raw_export_mode() -> String {
    "patch".to_string()
}

/// Ultra-fast raw 8-bit RGBA export for Photoshop UXP `ps.imaging.putPixels`.
/// When `target_w` & `target_h` are specified and differ from patch size (e.g. when PS capped
/// `getPixels` to `maxInferSize`), Rust resizes in-memory with Lanczos3 to exact 1:1 target
/// document coordinates so PS never needs error-prone `batchPlay` `transform`!
/// Binary payload format:
/// - Bytes 0..4   : ASCII "QRGB"
/// - Bytes 4..8   : width (u32 LE)
/// - Bytes 8..12  : height (u32 LE)
/// - Bytes 12..16 : components = 4 (u32 LE)
/// - Bytes 16..   : straight 8-bit RGBA chunky pixels (width * height * 4 bytes)
async fn api_export_raw(
    State(state): State<Arc<AppState>>,
    Path(session_id): Path<String>,
    Query(query): Query<RawExportQuery>,
) -> Result<Response, (StatusCode, Json<Value>)> {
    let session_arc = state
        .get_session(&session_id)
        .ok_or_else(|| err_resp(StatusCode::NOT_FOUND, "会话不存在".to_string()))?;

    let use_composite = query.mode.eq_ignore_ascii_case("composite");
    let req_tw = query.target_w.filter(|&v| v > 0 && v <= 16384);
    let req_th = query.target_h.filter(|&v| v > 0 && v <= 16384);
    let (w, h, payload) = tokio::task::spawn_blocking(move || {
        let guard = session_arc
            .lock()
            .map_err(|_| "会话状态锁异常".to_string())?;
        let base_img = if use_composite {
            &guard.master_image
        } else {
            guard.last_patch_rgba.as_ref().unwrap_or(&guard.master_image)
        };
        let (bw, bh) = base_img.dimensions();
        let resized_holder;
        let img = match (req_tw, req_th) {
            (Some(tw), Some(th)) if tw != bw || th != bh => {
                resized_holder = fast_resize_rgba(base_img, tw, th, true);
                &resized_holder
            }
            _ => base_img,
        };
        let (w, h) = img.dimensions();
        let raw = img.as_raw();
        let mut out = Vec::with_capacity(16 + raw.len());
        out.extend_from_slice(b"QRGB");
        out.extend_from_slice(&w.to_le_bytes());
        out.extend_from_slice(&h.to_le_bytes());
        out.extend_from_slice(&4u32.to_le_bytes());
        out.extend_from_slice(raw);
        Ok::<_, String>((w, h, out))
    })
    .await
    .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, format!("原始像素导出线程异常: {}", e)))?
    .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Ok(v) = HeaderValue::from_str(&w.to_string()) {
        headers.insert("x-image-width", v);
    }
    if let Ok(v) = HeaderValue::from_str(&h.to_string()) {
        headers.insert("x-image-height", v);
    }
    Ok((StatusCode::OK, headers, payload).into_response())
}

const EMBED_INDEX_HTML: &[u8] = include_bytes!("../web/index.html");
const EMBED_STYLE_CSS: &[u8] = include_bytes!("../web/style.css");
const EMBED_APP_JS: &[u8] = include_bytes!("../web/app.js");

async fn serve_static(uri: Uri) -> impl IntoResponse {
    let path = uri.path().trim_start_matches('/');
    let asset_path = if path.is_empty() { "index.html" } else { path };

    let built_in: Option<&'static [u8]> = match asset_path {
        "index.html" => Some(EMBED_INDEX_HTML),
        "style.css" => Some(EMBED_STYLE_CSS),
        "app.js" => Some(EMBED_APP_JS),
        _ => None,
    };

    if let Some(bytes) = built_in {
        let mime = guess_mime(asset_path);
        let mut headers = HeaderMap::new();
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
        return (StatusCode::OK, headers, bytes.to_vec()).into_response();
    }

    match WebAssets::get(asset_path) {
        Some(content) => {
            let mime = guess_mime(asset_path);
            let mut headers = HeaderMap::new();
            headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
            (StatusCode::OK, headers, content.data.into_owned()).into_response()
        }
        None => (StatusCode::NOT_FOUND, "404 Not Found").into_response(),
    }
}

#[cfg(test)]
mod web_asset_tests {
    use super::*;

    #[test]
    fn embedded_web_assets_are_non_empty() {
        assert!(EMBED_INDEX_HTML.len() > 1000);
        assert!(EMBED_STYLE_CSS.len() > 1000);
        assert!(EMBED_APP_JS.len() > 1000);
        let html = std::str::from_utf8(EMBED_INDEX_HTML).expect("valid utf8 index.html");
        assert!(html.contains("psToolbar"));
        assert!(html.contains("antsCanvas"));
        assert!(html.contains("preset-grid"));
        assert!(html.contains("slider-max-infer"));
        assert!(html.contains("chk-hd-restore"));
    }

    #[test]
    fn ui_sync_state_sanitizes_and_roundtrips() {
        let mut s = settings_store::UiSyncState::default();
        s.max_infer_size = 1550; // not multiple of 32
        s.feather_px = 999;
        s.context_multiplier = 9.0;
        s.presets.clear();
        s.sanitize();
        assert_eq!(s.max_infer_size % 32, 0);
        assert_eq!(s.feather_px, 50);
        assert!((s.context_multiplier - 2.5).abs() < 1e-5);
        assert!(!s.presets.is_empty());
        assert_eq!(s.active_preset_id, s.presets[0].id);
    }

    #[test]
    fn skin_mask_and_soft_alpha_refine_work() {
        let mut img = image::RgbaImage::from_pixel(64, 64, image::Rgba([30, 50, 90, 255]));
        // Paint warm skin-tone portrait patch in center
        for y in 16..48 {
            for x in 16..48 {
                img.put_pixel(x, y, image::Rgba([225, 178, 152, 255]));
            }
        }
        let skin_png = image_ops::generate_skin_mask_png(&img).expect("skin mask ok");
        let decoded = image::load_from_memory(&skin_png).expect("decode skin png").to_luma8();
        assert!(decoded.get_pixel(32, 32)[0] > 120, "center skin should be detected");
        assert!(decoded.get_pixel(4, 4)[0] < 30, "blue background should not be skin");

        let refined = image_ops::refine_soft_alpha_mask_png(&skin_png, 2, 30.0, 3, true)
            .expect("refine invert ok");
        let dec_ref = image::load_from_memory(&refined).expect("decode refined").to_luma8();
        assert!(dec_ref.get_pixel(4, 4)[0] > 180, "inverted corner should be white");
    }

    #[test]
    fn sample_signature_and_queue_lifecycle_work() {
        let warm = image::RgbaImage::from_pixel(64, 64, image::Rgba([230, 185, 145, 255]));
        let sig = samples::extract_color_signature(&warm);
        assert!(sig.warmth > 0.1, "warm image should have positive warmth");
        let desc = samples::describe_photo_lighting(&sig);
        assert!(!desc.is_empty());

        let mut q = queue::TaskQueueStore::new();
        let view = q.enqueue(queue::QueuedJobSpec {
            session_id: "s1".to_string(),
            photo_name: Some("IMG_001.RAW".to_string()),
            task_label: Some("智能消除".to_string()),
            task_type: Some("erase".to_string()),
            sample_id: None,
            mask_base64: None,
            ref_image_base64: None,
            prompt: None,
            mode: None,
            erase_engine: None,
            mask_render_mode: None,
            protect_foreground: None,
            harmonize_pass: None,
            harmonize_prompt: None,
            core_erode_px: None,
            matting_model: None,
            ref_lora_mode: None,
            enable_consistency_lora: None,
            consistency_weight: None,
            enable_noise_mask: None,
            color_restore_strength: None,
            context_multiplier: None,
            min_crop_size: None,
            max_infer_size: None,
            feather_px: None,
            feather_mode: None,
            fill_mask_holes: None,
            preserve_grain: None,
            enable_hd_restore: None,
            target_output_w: None,
            target_output_h: None,
            pre_cropped: None,
            erase_weight: None,
            dilate_px: None,
            stroke_w: None,
        });
        assert_eq!(view.task_label, "智能消除");
        assert_eq!(view.status, queue::QueueTaskStatus::Queued);
        let claimed = q.claim_next_queued();
        assert!(claimed.is_some());
        q.mark_failed(&view.id, "OOM".to_string());
        let retried = q.retry(&view.id).expect("retry ok");
        assert_eq!(retried.status, queue::QueueTaskStatus::Queued);
    }

    #[test]
    fn uxp_plugin_files_exist_and_manifest_is_valid_json() {
        let manifest_raw = std::fs::read_to_string("ps-uxp-plugin/manifest.json")
            .expect("manifest.json must exist");
        let parsed: serde_json::Value =
            serde_json::from_str(&manifest_raw).expect("manifest.json valid JSON");
        assert_eq!(parsed["manifestVersion"], 5);
        assert_eq!(parsed["main"], "index.html");
        assert!(std::path::Path::new("ps-uxp-plugin/index.html").exists());
        assert!(std::path::Path::new("ps-uxp-plugin/app.js").exists());
        assert!(std::path::Path::new("ps-uxp-plugin/ps-bridge.js").exists());
        assert!(std::path::Path::new("ps-uxp-plugin/api-client.js").exists());
        assert!(std::path::Path::new("ps-uxp-plugin/styles.css").exists());
    }

    #[test]
    fn uxp_lite_plugin_files_exist_and_manifest_is_valid_json() {
        let manifest_raw = std::fs::read_to_string("ps-uxp-lite/manifest.json")
            .expect("ps-uxp-lite/manifest.json must exist");
        let parsed: serde_json::Value =
            serde_json::from_str(&manifest_raw).expect("ps-uxp-lite/manifest.json valid JSON");
        assert_eq!(parsed["manifestVersion"], 5);
        assert_eq!(parsed["main"], "index.html");
        assert!(std::path::Path::new("ps-uxp-lite/index.html").exists());
        assert!(std::path::Path::new("ps-uxp-lite/app.js").exists());
        assert!(std::path::Path::new("ps-uxp-lite/ps-bridge.js").exists());
        assert!(std::path::Path::new("ps-uxp-lite/api-client.js").exists());
        assert!(std::path::Path::new("ps-uxp-lite/seg-client.js").exists());
        assert!(std::path::Path::new("ps-uxp-lite/seg-panel.js").exists());
        assert!(std::path::Path::new("ps-uxp-lite/styles.css").exists());
    }
}

pub(crate) fn guess_mime(path: &str) -> &'static str {
    if path.ends_with(".html") {
        "text/html; charset=utf-8"
    } else if path.ends_with(".css") {
        "text/css; charset=utf-8"
    } else if path.ends_with(".js") {
        "application/javascript; charset=utf-8"
    } else if path.ends_with(".json") {
        "application/json; charset=utf-8"
    } else if path.ends_with(".svg") {
        "image/svg+xml"
    } else if path.ends_with(".png") {
        "image/png"
    } else if path.ends_with(".jpg") || path.ends_with(".jpeg") {
        "image/jpeg"
    } else if path.ends_with(".ico") {
        "image/x-icon"
    } else {
        "application/octet-stream"
    }
}

pub(crate) fn err_resp(status: StatusCode, msg: String) -> (StatusCode, Json<Value>) {
    (status, Json(json!({ "error": msg })))
}
