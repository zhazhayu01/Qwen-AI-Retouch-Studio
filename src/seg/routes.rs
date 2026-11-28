use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use image::{ColorType, ImageEncoder};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Instant;

use super::ComposeParams;
use crate::state::AppState;

fn seg_err(status: StatusCode, msg: String) -> (StatusCode, Json<Value>) {
    (status, Json(json!({ "error": msg })))
}

fn header_str(headers: &HeaderMap, key: &str) -> Option<String> {
    headers
        .get(key)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn header_u32(headers: &HeaderMap, key: &str) -> Option<u32> {
    header_str(headers, key).and_then(|s| s.parse::<u32>().ok())
}

pub async fn api_seg_status(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    (StatusCode::OK, Json(state.seg.status()))
}

/// POST /api/seg/prepare
/// Receives PS active canvas pixels once (raw RGB8/RGBA8 local or JPEG/PNG remote) and uploads to ComfyUI.
pub async fn api_seg_prepare(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if body.is_empty() {
        return Err(seg_err(StatusCode::BAD_REQUEST, "缺少画布图像数据".to_string()));
    }

    let doc_id = header_str(&headers, "x-doc-id").unwrap_or_else(|| "default".to_string());
    let pixel_epoch = header_str(&headers, "x-pixel-epoch").unwrap_or_else(|| "0".to_string());
    let format = header_str(&headers, "x-pixel-format")
        .unwrap_or_else(|| "rgb8".to_string())
        .to_ascii_lowercase();
    let force = header_str(&headers, "x-force-refresh")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    let hdr_w = header_u32(&headers, "x-width");
    let hdr_h = header_u32(&headers, "x-height");
    let orig_w_hdr = header_u32(&headers, "x-orig-width");
    let orig_h_hdr = header_u32(&headers, "x-orig-height");

    let (rgb, w, h) = tokio::task::spawn_blocking(move || -> Result<_, String> {
        match format.as_str() {
            "rgb8" => {
                let w = hdr_w.ok_or_else(|| "缺少 X-Width".to_string())?;
                let h = hdr_h.ok_or_else(|| "缺少 X-Height".to_string())?;
                let expected = (w as usize) * (h as usize) * 3;
                if body.len() != expected {
                    return Err(format!("RGB8 长度不匹配: {} != {}", body.len(), expected));
                }
                Ok((body.to_vec(), w, h))
            }
            "rgba8" => {
                let w = hdr_w.ok_or_else(|| "缺少 X-Width".to_string())?;
                let h = hdr_h.ok_or_else(|| "缺少 X-Height".to_string())?;
                let expected = (w as usize) * (h as usize) * 4;
                if body.len() != expected {
                    return Err(format!("RGBA8 长度不匹配: {} != {}", body.len(), expected));
                }
                let mut rgb = Vec::with_capacity((w as usize) * (h as usize) * 3);
                for px in body.chunks_exact(4) {
                    rgb.push(px[0]);
                    rgb.push(px[1]);
                    rgb.push(px[2]);
                }
                Ok((rgb, w, h))
            }
            "jpeg" | "jpg" | "png" | "webp" => {
                let dyn_im = image::load_from_memory(&body)
                    .map_err(|e| format!("解码紧凑图像失败: {}", e))?;
                let rgb_im = dyn_im.to_rgb8();
                let (w, h) = rgb_im.dimensions();
                Ok((rgb_im.into_raw(), w, h))
            }
            other => Err(format!("不支持的图像格式: {}", other)),
        }
    })
    .await
    .map_err(|e| seg_err(StatusCode::INTERNAL_SERVER_ERROR, format!("解码线程异常: {}", e)))?
    .map_err(|e| seg_err(StatusCode::BAD_REQUEST, e))?;

    let orig_w = orig_w_hdr.unwrap_or(w).max(1);
    let orig_h = orig_h_hdr.unwrap_or(h).max(1);
    let backend = state.get_backend();

    let res = state
        .seg
        .prepare_document(&backend, doc_id, pixel_epoch, rgb, w, h, orig_w, orig_h, force)
        .await
        .map_err(|e| seg_err(StatusCode::BAD_GATEWAY, e))?;

    Ok(Json(json!(res)))
}

#[derive(Debug, Deserialize)]
pub struct QueryTermsRequest {
    pub doc_id: String,
    pub terms: Vec<String>,
    #[serde(default)]
    pub use_vitmatte: bool,
    #[serde(default)]
    pub force: bool,
}

/// POST /api/seg/query
/// Ensures every requested semantic term is segmented via ComfyUI SAM 3.1 and cached in RAM.
pub async fn api_seg_query(
    State(state): State<Arc<AppState>>,
    Json(req): Json<QueryTermsRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if req.terms.is_empty() {
        return Err(seg_err(StatusCode::BAD_REQUEST, "请提供至少一个语义词".to_string()));
    }
    let started = Instant::now();
    let backend = state.get_backend();
    let mut items = Vec::with_capacity(req.terms.len());
    for term in &req.terms {
        let trimmed = term.trim();
        if trimmed.is_empty() {
            continue;
        }
        let item = state
            .seg
            .ensure_term(&backend, &req.doc_id, trimmed, req.use_vitmatte, req.force)
            .await
            .map_err(|e| seg_err(StatusCode::BAD_GATEWAY, e))?;
        items.push(item);
    }

    Ok(Json(json!({
        "doc_id": req.doc_id,
        "use_vitmatte": req.use_vitmatte,
        "items": items,
        "elapsed_ms": started.elapsed().as_millis() as u64
    })))
}

#[derive(Debug, Deserialize)]
pub struct PointCoord {
    pub x: f32,
    pub y: f32,
}

#[derive(Debug, Deserialize)]
pub struct QueryPointsRequest {
    pub doc_id: String,
    #[serde(default = "default_points_channel")]
    pub channel: String,
    #[serde(default)]
    pub positive: Vec<PointCoord>,
    #[serde(default)]
    pub negative: Vec<PointCoord>,
    #[serde(default)]
    pub use_vitmatte: bool,
}

fn default_points_channel() -> String {
    "点选物体".to_string()
}

/// POST /api/seg/points
/// Interactive positive/negative click-to-segment via ComfyUI SAM 3.1.
pub async fn api_seg_points(
    State(state): State<Arc<AppState>>,
    Json(req): Json<QueryPointsRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if req.positive.is_empty() {
        return Err(seg_err(
            StatusCode::BAD_REQUEST,
            "请至少左键点击 1 个目标物体位置".to_string(),
        ));
    }
    let pos: Vec<(f32, f32)> = req.positive.iter().map(|p| (p.x, p.y)).collect();
    let neg: Vec<(f32, f32)> = req.negative.iter().map(|p| (p.x, p.y)).collect();
    let backend = state.get_backend();
    let item = state
        .seg
        .query_points(&backend, &req.doc_id, &req.channel, &pos, &neg, req.use_vitmatte)
        .await
        .map_err(|e| seg_err(StatusCode::BAD_GATEWAY, e))?;
    Ok(Json(json!({
        "doc_id": req.doc_id,
        "item": item
    })))
}

#[derive(Debug, Deserialize)]
pub struct PreviewQuery {
    #[serde(default)]
    pub max_side: Option<u32>,
}

/// GET /api/seg/preview/:doc_id?max_side=1200
/// Returns the clean base canvas JPEG (360px for narrow panel, up to 1200px for enlarged zoom dialog).
pub async fn api_seg_base_preview(
    State(state): State<Arc<AppState>>,
    Path(doc_id): Path<String>,
    Query(q): Query<PreviewQuery>,
) -> Result<Response, (StatusCode, Json<Value>)> {
    let seg = state.seg.clone();
    let max_side = q.max_side;
    let jpg = tokio::task::spawn_blocking(move || seg.get_base_preview_jpeg(&doc_id, max_side))
        .await
        .map_err(|e| seg_err(StatusCode::INTERNAL_SERVER_ERROR, format!("预览线程异常: {}", e)))?
        .map_err(|e| seg_err(StatusCode::NOT_FOUND, e))?;
    let mut resp = (StatusCode::OK, jpg).into_response();
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("image/jpeg"),
    );
    Ok(resp)
}

#[derive(Debug, Deserialize)]
pub struct QueryBboxRequest {
    pub doc_id: String,
    #[serde(default = "default_bbox_channel")]
    pub channel: String,
    pub x: f32, // normalized 0..1
    pub y: f32,
    pub width: f32,
    pub height: f32,
    #[serde(default)]
    pub use_vitmatte: bool,
}

fn default_bbox_channel() -> String {
    "框选物体".to_string()
}

/// POST /api/seg/bbox
/// Bounding-box prompted auto-snap via ComfyUI SAM 3.1 (from PS Marquee / Lasso selection!).
pub async fn api_seg_bbox(
    State(state): State<Arc<AppState>>,
    Json(req): Json<QueryBboxRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if req.width <= 0.0 || req.height <= 0.0 {
        return Err(seg_err(
            StatusCode::BAD_REQUEST,
            "请先在 PS 画布上用矩形选框或套索粗略框选物体".to_string(),
        ));
    }
    let backend = state.get_backend();
    let item = state
        .seg
        .query_bbox(
            &backend,
            &req.doc_id,
            &req.channel,
            req.x,
            req.y,
            req.width,
            req.height,
            req.use_vitmatte,
        )
        .await
        .map_err(|e| seg_err(StatusCode::BAD_GATEWAY, e))?;
    Ok(Json(json!({
        "doc_id": req.doc_id,
        "item": item
    })))
}

/// POST /api/seg/compose
/// Composes cached SAM 3.1 term masks (include/exclude/invert/expand/feather) in pure CPU RAM (<5ms).
pub async fn api_seg_compose(
    State(state): State<Arc<AppState>>,
    Json(params): Json<ComposeParams>,
) -> Result<Response, (StatusCode, Json<Value>)> {
    let started = Instant::now();
    let seg = state.seg.clone();
    let compact = params.compact;
    let is_preview_jpeg = params.output_mode == "preview_jpeg";

    let (payload, out_w, out_h, flags) = tokio::task::spawn_blocking(move || -> Result<_, String> {
        if is_preview_jpeg {
            let (rgb, w, h) = seg.compose_preview_overlay_rgb(&params)?;
            let mut jpg_bytes = Vec::new();
            let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpg_bytes, 84);
            encoder
                .write_image(&rgb, w, h, ColorType::Rgb8.into())
                .map_err(|e| format!("编码预览 JPEG 失败: {}", e))?;
            return Ok((jpg_bytes, w, h, 2u32));
        }
        let (gray, w, h) = seg.compose(&params)?;
        if compact {
            let mut png_bytes = Vec::new();
            let encoder = image::codecs::png::PngEncoder::new(&mut png_bytes);
            encoder
                .write_image(&gray, w, h, ColorType::L8.into())
                .map_err(|e| format!("编码紧凑蒙版 PNG 失败: {}", e))?;
            Ok((png_bytes, w, h, 1u32))
        } else {
            Ok((gray, w, h, 0u32))
        }
    })
    .await
    .map_err(|e| seg_err(StatusCode::INTERNAL_SERVER_ERROR, format!("组合蒙版线程异常: {}", e)))?
    .map_err(|e| seg_err(StatusCode::BAD_REQUEST, e))?;

    let mut frame = Vec::with_capacity(12 + payload.len());
    frame.extend_from_slice(&out_w.to_le_bytes());
    frame.extend_from_slice(&out_h.to_le_bytes());
    frame.extend_from_slice(&flags.to_le_bytes());
    frame.extend_from_slice(&payload);

    let elapsed_ms = started.elapsed().as_millis();
    let mut resp = (StatusCode::OK, frame).into_response();
    let hdrs = resp.headers_mut();
    hdrs.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    if let Ok(v) = HeaderValue::from_str(&elapsed_ms.to_string()) {
        hdrs.insert("x-seg-elapsed-ms", v);
    }
    if let Ok(v) = HeaderValue::from_str(&out_w.to_string()) {
        hdrs.insert("x-mask-width", v);
    }
    if let Ok(v) = HeaderValue::from_str(&out_h.to_string()) {
        hdrs.insert("x-mask-height", v);
    }
    Ok(resp)
}
