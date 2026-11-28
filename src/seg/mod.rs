pub mod ops;
pub mod routes;

use image::{ColorType, ImageEncoder};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, RwLock};
use std::time::Instant;

use self::ops::{
    close_and_fill_holes_gray8, feather_gray8, morph_expand_gray8, resize_gray8, resize_rgb8,
    translate_studio_prompt,
};
use crate::state::InferenceBackend;

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SegConfig {
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(default = "default_sam3_threshold")]
    pub sam3_threshold: f32,
    #[serde(default = "default_sam3_refine_iterations")]
    pub sam3_refine_iterations: u32,
    #[serde(default = "default_max_cached_docs")]
    pub max_cached_docs: usize,
    #[serde(default = "default_work_max_side")]
    pub work_max_side: u32,
}

impl Default for SegConfig {
    fn default() -> Self {
        Self {
            enabled: default_enabled(),
            sam3_threshold: default_sam3_threshold(),
            sam3_refine_iterations: default_sam3_refine_iterations(),
            max_cached_docs: default_max_cached_docs(),
            work_max_side: default_work_max_side(),
        }
    }
}

fn default_enabled() -> bool {
    true
}
fn default_sam3_threshold() -> f32 {
    0.40
}
fn default_sam3_refine_iterations() -> u32 {
    3
}
fn default_max_cached_docs() -> usize {
    5
}
fn default_work_max_side() -> u32 {
    2048
}

#[derive(Debug, Clone, Serialize)]
pub struct SegStatus {
    pub enabled: bool,
    pub engine: String,
    pub cached_docs: usize,
    pub work_max_side: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct PrepareResult {
    pub doc_id: String,
    pub pixel_epoch: String,
    pub work_width: u32,
    pub work_height: u32,
    pub orig_width: u32,
    pub orig_height: u32,
    pub cache_hit: bool,
    pub cached_terms: Vec<String>,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct TermQueryItem {
    pub term: String,
    pub prompt_en: String,
    pub cache_hit: bool,
    pub coverage_pct: f32,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ComposeParams {
    pub doc_id: String,
    #[serde(default)]
    pub include: Vec<String>,
    #[serde(default)]
    pub exclude: Vec<String>,
    #[serde(default)]
    pub use_vitmatte: bool,
    #[serde(default = "default_fill_holes")]
    pub fill_holes: bool,
    #[serde(default)]
    pub invert: bool,
    #[serde(default)]
    pub expand_px: i32,
    #[serde(default)]
    pub feather_px: f32,
    #[serde(default = "default_output_mode")]
    pub output_mode: String, // "preview_jpeg" | "mask" | "target"
    #[serde(default)]
    pub preview_max_side: Option<u32>,
    #[serde(default)]
    pub target_width: Option<u32>,
    #[serde(default)]
    pub target_height: Option<u32>,
    #[serde(default)]
    pub compact: bool,
}

fn default_output_mode() -> String {
    "preview_jpeg".to_string()
}

fn default_fill_holes() -> bool {
    true
}

pub struct SegDocCache {
    pub doc_id: String,
    pub pixel_epoch: String,
    pub work_w: u32,
    pub work_h: u32,
    pub orig_w: u32,
    pub orig_h: u32,
    pub work_rgb: Vec<u8>,
    pub comfy_image_name: String,
    pub preview_w: u32,
    pub preview_h: u32,
    pub preview_rgb: Vec<u8>,
    /// Keyed by canonical cache key (`"{en_prompt}|raw"` or `"{en_prompt}|vit"`) -> work_w * work_h u8 mask
    pub term_masks: HashMap<String, Vec<u8>>,
}

struct SegCacheStore {
    max_docs: usize,
    order: VecDeque<String>,
    docs: HashMap<String, SegDocCache>,
}

impl SegCacheStore {
    fn new(max_docs: usize) -> Self {
        Self {
            max_docs: max_docs.max(1),
            order: VecDeque::new(),
            docs: HashMap::new(),
        }
    }

    fn insert(&mut self, doc: SegDocCache) {
        let id = doc.doc_id.clone();
        self.order.retain(|k| k != &id);
        self.order.push_back(id.clone());
        self.docs.insert(id, doc);
        while self.docs.len() > self.max_docs {
            if let Some(evict) = self.order.pop_front() {
                self.docs.remove(&evict);
            }
        }
    }
}

pub fn term_cache_key(term: &str, use_vitmatte: bool) -> (String, String) {
    let en = translate_studio_prompt(term);
    let suffix = if use_vitmatte { "vit" } else { "raw" };
    (format!("{}|{}", en.to_ascii_lowercase(), suffix), en)
}

pub struct SegManager {
    pub config: SegConfig,
    cache: RwLock<SegCacheStore>,
}

impl SegManager {
    pub fn new(config: SegConfig) -> Arc<Self> {
        let max_docs = config.max_cached_docs.max(1);
        Arc::new(Self {
            config,
            cache: RwLock::new(SegCacheStore::new(max_docs)),
        })
    }

    pub fn status(&self) -> SegStatus {
        let cached_docs = self.cache.read().map(|c| c.docs.len()).unwrap_or(0);
        SegStatus {
            enabled: self.config.enabled,
            engine: "comfyui-sam3.1".to_string(),
            cached_docs,
            work_max_side: self.config.work_max_side,
        }
    }

    /// Sync active PS canvas pixels once into ComfyUI input + Rust preview cache.
    pub async fn prepare_document(
        &self,
        backend: &InferenceBackend,
        doc_id: String,
        pixel_epoch: String,
        rgb: Vec<u8>,
        width: u32,
        height: u32,
        orig_w: u32,
        orig_h: u32,
        force: bool,
    ) -> Result<PrepareResult, String> {
        if !self.config.enabled {
            return Err("智能语义选区未启用".to_string());
        }
        let started = Instant::now();

        if !force {
            if let Ok(store) = self.cache.read() {
                if let Some(hit) = store.docs.get(&doc_id) {
                    if hit.pixel_epoch == pixel_epoch {
                        return Ok(PrepareResult {
                            doc_id: hit.doc_id.clone(),
                            pixel_epoch: hit.pixel_epoch.clone(),
                            work_width: hit.work_w,
                            work_height: hit.work_h,
                            orig_width: hit.orig_w,
                            orig_height: hit.orig_h,
                            cache_hit: true,
                            cached_terms: hit.term_masks.keys().cloned().collect(),
                            elapsed_ms: started.elapsed().as_millis() as u64,
                        });
                    }
                }
            }
        }

        // Encode working RGB + compact 360px preview RGB on blocking pool (keep work_rgb for HD zoom popup!)
        let (png_bytes, work_rgb, preview_w, preview_h, preview_rgb) =
            tokio::task::spawn_blocking(move || -> Result<_, String> {
                let mut png_buf = Vec::new();
                let enc = image::codecs::png::PngEncoder::new(&mut png_buf);
                enc.write_image(&rgb, width, height, ColorType::Rgb8.into())
                    .map_err(|e| format!("编码上传图 PNG 失败: {}", e))?;

                let pmax = 360u32;
                let cur_max = width.max(height).max(1);
                let (pw, ph, prgb) = if cur_max <= pmax {
                    (width, height, rgb.clone())
                } else {
                    let s = pmax as f32 / cur_max as f32;
                    let pw = ((width as f32 * s).round() as u32).max(1);
                    let ph = ((height as f32 * s).round() as u32).max(1);
                    let r = resize_rgb8(&rgb, width, height, pw, ph)?;
                    (pw, ph, r)
                };
                Ok((png_buf, rgb, pw, ph, prgb))
            })
            .await
            .map_err(|e| format!("图像编码线程异常: {}", e))??;

        let upload_name = format!("pe_sam3_doc_{}_{}.png", doc_id, uuid::Uuid::new_v4().simple());
        let comfy_image_name = backend.upload_seg_image(&upload_name, png_bytes).await?;

        let doc_cache = SegDocCache {
            doc_id: doc_id.clone(),
            pixel_epoch: pixel_epoch.clone(),
            work_w: width,
            work_h: height,
            orig_w,
            orig_h,
            work_rgb,
            comfy_image_name: comfy_image_name.clone(),
            preview_w,
            preview_h,
            preview_rgb,
            term_masks: HashMap::new(),
        };

        if let Ok(mut store) = self.cache.write() {
            store.insert(doc_cache);
        }

        let elapsed_ms = started.elapsed().as_millis() as u64;
        println!(
            "[SEG-PREPARE] doc={} epoch={} {}x{} (orig {}x{}) comfy={} elapsed={}ms",
            doc_id, pixel_epoch, width, height, orig_w, orig_h, comfy_image_name, elapsed_ms
        );

        Ok(PrepareResult {
            doc_id,
            pixel_epoch,
            work_width: width,
            work_height: height,
            orig_width: orig_w,
            orig_height: orig_h,
            cache_hit: false,
            cached_terms: Vec::new(),
            elapsed_ms,
        })
    }

    /// Ensure a single semantic term mask is computed via ComfyUI SAM 3.1 and cached in RAM.
    pub async fn ensure_term(
        &self,
        backend: &InferenceBackend,
        doc_id: &str,
        raw_term: &str,
        use_vitmatte: bool,
        force: bool,
    ) -> Result<TermQueryItem, String> {
        let started = Instant::now();
        let (key, prompt_en) = term_cache_key(raw_term, use_vitmatte);
        if prompt_en.trim().is_empty() {
            return Err("语义词不能为空".to_string());
        }

        // Check existing cache + fetch doc metadata
        let (comfy_name, work_w, work_h, existing_cov) = {
            let store = self
                .cache
                .read()
                .map_err(|_| "语义缓存读锁异常".to_string())?;
            let doc = store
                .docs
                .get(doc_id)
                .ok_or_else(|| format!("文档 {} 尚未同步画布，请先点击刷新", doc_id))?;
            let hit = if !force {
                doc.term_masks.get(&key).map(|m| {
                    let c = m.iter().filter(|&&v| v >= 128).count();
                    (c as f32 / m.len().max(1) as f32) * 100.0
                })
            } else {
                None
            };
            (doc.comfy_image_name.clone(), doc.work_w, doc.work_h, hit)
        };

        if let Some(cov) = existing_cov {
            return Ok(TermQueryItem {
                term: raw_term.to_string(),
                prompt_en,
                cache_hit: true,
                coverage_pct: (cov * 10.0).round() / 10.0,
                elapsed_ms: started.elapsed().as_millis() as u64,
            });
        }

        let mask_png = backend
            .segment_text(
                &comfy_name,
                &prompt_en,
                self.config.sam3_threshold,
                self.config.sam3_refine_iterations,
                use_vitmatte,
            )
            .await?;

        let (mask_gray, cov) = tokio::task::spawn_blocking(move || -> Result<_, String> {
            let dyn_im = image::load_from_memory(&mask_png)
                .map_err(|e| format!("解码 SAM3 返回蒙版失败: {}", e))?;
            let luma = dyn_im.to_luma8();
            let (mw, mh) = luma.dimensions();
            let raw = luma.into_raw();
            let resized = if mw == work_w && mh == work_h {
                raw
            } else {
                resize_gray8(&raw, mw, mh, work_w, work_h)?
            };
            let active = resized.iter().filter(|&&v| v >= 128).count();
            let cov = (active as f32 / resized.len().max(1) as f32) * 100.0;
            Ok((resized, cov))
        })
        .await
        .map_err(|e| format!("蒙版解码线程异常: {}", e))??;

        if let Ok(mut store) = self.cache.write() {
            if let Some(doc) = store.docs.get_mut(doc_id) {
                doc.term_masks.insert(key, mask_gray);
            }
        }

        let elapsed_ms = started.elapsed().as_millis() as u64;
        println!(
            "[SEG-SAM3] doc={} term='{}' -> '{}' vitmatte={} cov={:.1}% elapsed={}ms",
            doc_id, raw_term, prompt_en, use_vitmatte, cov, elapsed_ms
        );

        Ok(TermQueryItem {
            term: raw_term.to_string(),
            prompt_en,
            cache_hit: false,
            coverage_pct: (cov * 10.0).round() / 10.0,
            elapsed_ms,
        })
    }

    pub fn get_base_preview_jpeg(&self, doc_id: &str, max_side: Option<u32>) -> Result<Vec<u8>, String> {
        let store = self
            .cache
            .read()
            .map_err(|_| "语义缓存读锁异常".to_string())?;
        let doc = store
            .docs
            .get(doc_id)
            .ok_or_else(|| format!("文档 {} 尚未同步画布", doc_id))?;

        let req_max = max_side.unwrap_or(360).clamp(240, 1600);
        let (pw, ph, owned_rgb): (u32, u32, Option<Vec<u8>>) = if req_max <= 380 {
            (doc.preview_w, doc.preview_h, None)
        } else {
            let cur_max = doc.work_w.max(doc.work_h).max(1);
            if cur_max <= req_max {
                (doc.work_w, doc.work_h, Some(doc.work_rgb.clone()))
            } else {
                let s = req_max as f32 / cur_max as f32;
                let w = ((doc.work_w as f32 * s).round() as u32).max(1);
                let h = ((doc.work_h as f32 * s).round() as u32).max(1);
                let r = resize_rgb8(&doc.work_rgb, doc.work_w, doc.work_h, w, h)?;
                (w, h, Some(r))
            }
        };
        let src_slice = owned_rgb.as_deref().unwrap_or(&doc.preview_rgb);
        let mut jpg = Vec::new();
        let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpg, 86);
        enc.write_image(src_slice, pw, ph, ColorType::Rgb8.into())
            .map_err(|e| format!("编码基础预览 JPEG 失败: {}", e))?;
        Ok(jpg)
    }

    /// Run SAM 3.1 positive/negative point-click segmentation and cache result under `channel_name` (e.g. `"点选物体"`, `"物体1"`).
    pub async fn query_points(
        &self,
        backend: &InferenceBackend,
        doc_id: &str,
        channel_name: &str,
        positive_norm: &[(f32, f32)],
        negative_norm: &[(f32, f32)],
        use_vitmatte: bool,
    ) -> Result<TermQueryItem, String> {
        let started = Instant::now();
        let (comfy_name, work_w, work_h) = {
            let store = self
                .cache
                .read()
                .map_err(|_| "语义缓存读锁异常".to_string())?;
            let doc = store
                .docs
                .get(doc_id)
                .ok_or_else(|| format!("文档 {} 尚未同步画布，请先点击同步画布", doc_id))?;
            (doc.comfy_image_name.clone(), doc.work_w, doc.work_h)
        };

        let pos_px: Vec<(i32, i32)> = positive_norm
            .iter()
            .map(|&(nx, ny)| {
                (
                    (nx.clamp(0.0, 1.0) * (work_w.saturating_sub(1)) as f32).round() as i32,
                    (ny.clamp(0.0, 1.0) * (work_h.saturating_sub(1)) as f32).round() as i32,
                )
            })
            .collect();
        let neg_px: Vec<(i32, i32)> = negative_norm
            .iter()
            .map(|&(nx, ny)| {
                (
                    (nx.clamp(0.0, 1.0) * (work_w.saturating_sub(1)) as f32).round() as i32,
                    (ny.clamp(0.0, 1.0) * (work_h.saturating_sub(1)) as f32).round() as i32,
                )
            })
            .collect();

        let mask_png = backend
            .segment_points(
                &comfy_name,
                &pos_px,
                &neg_px,
                self.config.sam3_threshold,
                self.config.sam3_refine_iterations,
                use_vitmatte,
            )
            .await?;

        let (mask_gray, cov) = tokio::task::spawn_blocking(move || -> Result<_, String> {
            let dyn_im = image::load_from_memory(&mask_png)
                .map_err(|e| format!("解码 SAM3 点选蒙版失败: {}", e))?;
            let luma = dyn_im.to_luma8();
            let (mw, mh) = luma.dimensions();
            let raw = luma.into_raw();
            let resized = if mw == work_w && mh == work_h {
                raw
            } else {
                resize_gray8(&raw, mw, mh, work_w, work_h)?
            };
            let active = resized.iter().filter(|&&v| v >= 128).count();
            let cov = (active as f32 / resized.len().max(1) as f32) * 100.0;
            Ok((resized, cov))
        })
        .await
        .map_err(|e| format!("蒙版解码线程异常: {}", e))??;

        let ch = if channel_name.trim().is_empty() { "点选物体" } else { channel_name.trim() };
        let (key, _) = term_cache_key(ch, use_vitmatte);
        if let Ok(mut store) = self.cache.write() {
            if let Some(doc) = store.docs.get_mut(doc_id) {
                doc.term_masks.insert(key, mask_gray);
            }
        }

        let elapsed_ms = started.elapsed().as_millis() as u64;
        println!(
            "[SEG-SAM3-PTS] doc={} ch='{}' +{}pts -{}pts vitmatte={} cov={:.1}% elapsed={}ms",
            doc_id,
            ch,
            pos_px.len(),
            neg_px.len(),
            use_vitmatte,
            cov,
            elapsed_ms
        );

        Ok(TermQueryItem {
            term: ch.to_string(),
            prompt_en: format!("points(+{},-{})", pos_px.len(), neg_px.len()),
            cache_hit: false,
            coverage_pct: (cov * 10.0).round() / 10.0,
            elapsed_ms,
        })
    }

    /// Run SAM 3.1 bounding-box snap segmentation (from PS Marquee / Lasso box) and store under
    /// a named channel (e.g. `"框选物体"` or `"物体1"`, `"物体2"` for multi-object union!).
    #[allow(clippy::too_many_arguments)]
    pub async fn query_bbox(
        &self,
        backend: &InferenceBackend,
        doc_id: &str,
        channel_name: &str,
        nx: f32,
        ny: f32,
        nw: f32,
        nh: f32,
        use_vitmatte: bool,
    ) -> Result<TermQueryItem, String> {
        let started = Instant::now();
        let (comfy_name, work_w, work_h) = {
            let store = self
                .cache
                .read()
                .map_err(|_| "语义缓存读锁异常".to_string())?;
            let doc = store
                .docs
                .get(doc_id)
                .ok_or_else(|| format!("文档 {} 尚未同步画布，请先点击同步画布", doc_id))?;
            (doc.comfy_image_name.clone(), doc.work_w, doc.work_h)
        };

        let bx = (nx.clamp(0.0, 1.0) * work_w as f32).round() as i32;
        let by = (ny.clamp(0.0, 1.0) * work_h as f32).round() as i32;
        let bw = (nw.clamp(0.0, 1.0) * work_w as f32).round().max(8.0) as i32;
        let bh = (nh.clamp(0.0, 1.0) * work_h as f32).round().max(8.0) as i32;

        // Slightly lower threshold (0.30) inside user's explicit bbox catches patterned/glossy parts cleanly!
        let bbox_thresh = (self.config.sam3_threshold - 0.10).max(0.25);
        let mask_png = backend
            .segment_bbox(
                &comfy_name,
                bx,
                by,
                bw,
                bh,
                bbox_thresh,
                self.config.sam3_refine_iterations,
                use_vitmatte,
            )
            .await?;

        let (mask_gray, cov) = tokio::task::spawn_blocking(move || -> Result<_, String> {
            let dyn_im = image::load_from_memory(&mask_png)
                .map_err(|e| format!("解码 SAM3 框选蒙版失败: {}", e))?;
            let luma = dyn_im.to_luma8();
            let (mw, mh) = luma.dimensions();
            let raw = luma.into_raw();
            let resized = if mw == work_w && mh == work_h {
                raw
            } else {
                resize_gray8(&raw, mw, mh, work_w, work_h)?
            };
            let active = resized.iter().filter(|&&v| v >= 128).count();
            let cov = (active as f32 / resized.len().max(1) as f32) * 100.0;
            Ok((resized, cov))
        })
        .await
        .map_err(|e| format!("蒙版解码线程异常: {}", e))??;

        let (key, _) = term_cache_key(channel_name, use_vitmatte);
        if let Ok(mut store) = self.cache.write() {
            if let Some(doc) = store.docs.get_mut(doc_id) {
                doc.term_masks.insert(key, mask_gray);
            }
        }

        let elapsed_ms = started.elapsed().as_millis() as u64;
        println!(
            "[SEG-SAM3-BBOX] doc={} ch='{}' box=({},{},{}x{}) vitmatte={} cov={:.1}% elapsed={}ms",
            doc_id, channel_name, bx, by, bw, bh, use_vitmatte, cov, elapsed_ms
        );

        Ok(TermQueryItem {
            term: channel_name.to_string(),
            prompt_en: format!("bbox({},{},{}x{})", bx, by, bw, bh),
            cache_hit: false,
            coverage_pct: (cov * 10.0).round() / 10.0,
            elapsed_ms,
        })
    }

    pub fn compose(&self, params: &ComposeParams) -> Result<(Vec<u8>, u32, u32), String> {
        let store = self
            .cache
            .read()
            .map_err(|_| "语义缓存读锁异常".to_string())?;
        let doc = store
            .docs
            .get(&params.doc_id)
            .ok_or_else(|| format!("文档 {} 尚未同步画布，请先刷新", params.doc_id))?;

        let w = doc.work_w as usize;
        let h = doc.work_h as usize;
        let n = w * h;

        let resolve_mask = |term: &str| -> Option<&[u8]> {
            let (k_pref, _) = term_cache_key(term, params.use_vitmatte);
            if let Some(m) = doc.term_masks.get(&k_pref) {
                return Some(m.as_slice());
            }
            // Fallback to the other variant if cached
            let (k_alt, _) = term_cache_key(term, !params.use_vitmatte);
            doc.term_masks.get(&k_alt).map(|m| m.as_slice())
        };

        let inc_masks: Vec<&[u8]> = params
            .include
            .iter()
            .filter_map(|t| resolve_mask(t))
            .collect();
        let exc_masks: Vec<&[u8]> = params
            .exclude
            .iter()
            .filter_map(|t| resolve_mask(t))
            .collect();

        if inc_masks.is_empty() {
            return Err("请先选择或输入至少一个语义词".to_string());
        }

        // 1. Pure CPU parallel boolean union / subtract / invert (< 2ms)
        let mut mask = vec![0u8; n];
        mask.par_iter_mut().enumerate().for_each(|(i, dst)| {
            let mut inc = 0u8;
            for m in &inc_masks {
                let v = m[i];
                if v > inc {
                    inc = v;
                }
            }
            if !exc_masks.is_empty() {
                let mut exc = 0u8;
                for m in &exc_masks {
                    let v = m[i];
                    if v > exc {
                        exc = v;
                    }
                }
                inc = inc.saturating_sub(exc);
            }
            *dst = if params.invert {
                255u8.saturating_sub(inc)
            } else {
                inc
            };
        });

        // 1b. Optional hole-filling + morphological closing (seals speckled/patterned object holes!)
        if params.fill_holes && !params.invert {
            let close_r = ((doc.work_w.max(doc.work_h) as f32) * 0.004)
                .round()
                .clamp(3.0, 10.0) as i32;
            mask = close_and_fill_holes_gray8(&mask, w, h, close_r);
        }

        // 2. Morphology expand / contract scaled to working canvas
        let scale_to_work = if doc.orig_w.max(doc.orig_h) > 0 {
            doc.work_w.max(doc.work_h) as f32 / doc.orig_w.max(doc.orig_h) as f32
        } else {
            1.0
        };
        let work_expand = if params.expand_px != 0 {
            let scaled = (params.expand_px as f32 * scale_to_work).round() as i32;
            if scaled == 0 {
                params.expand_px.signum()
            } else {
                scaled
            }
        } else {
            0
        };
        if work_expand != 0 {
            mask = morph_expand_gray8(&mask, w, h, work_expand);
        }

        // 3. Feather blur
        let work_feather = if params.feather_px > 0.0 {
            (params.feather_px * scale_to_work).max(1.0)
        } else {
            0.0
        };
        if work_feather > 0.0 {
            mask = feather_gray8(&mask, w, h, work_feather);
        }

        let (out_w, out_h) = match params.output_mode.as_str() {
            "preview" | "preview_jpeg" => {
                let req_max = params.preview_max_side.unwrap_or(360).clamp(240, 1600);
                if req_max <= 380 {
                    (doc.preview_w, doc.preview_h)
                } else {
                    let cur_max = doc.work_w.max(doc.work_h).max(1);
                    if cur_max <= req_max {
                        (doc.work_w, doc.work_h)
                    } else {
                        let s = req_max as f32 / cur_max as f32;
                        (
                            ((doc.work_w as f32 * s).round() as u32).max(1),
                            ((doc.work_h as f32 * s).round() as u32).max(1),
                        )
                    }
                }
            }
            "target" => (
                params.target_width.unwrap_or(doc.orig_w).max(1),
                params.target_height.unwrap_or(doc.orig_h).max(1),
            ),
            _ => (doc.work_w, doc.work_h),
        };

        let final_mask = resize_gray8(&mask, doc.work_w, doc.work_h, out_w, out_h)?;
        Ok((final_mask, out_w, out_h))
    }

    pub fn compose_preview_overlay_rgb(
        &self,
        params: &ComposeParams,
    ) -> Result<(Vec<u8>, u32, u32), String> {
        let (mask, mw, mh) = self.compose(params)?;
        let store = self
            .cache
            .read()
            .map_err(|_| "语义缓存读锁异常".to_string())?;
        let doc = store
            .docs
            .get(&params.doc_id)
            .ok_or_else(|| "预览底图缓存缺失".to_string())?;
        let owned_rgb: Option<Vec<u8>> = if mw == doc.preview_w && mh == doc.preview_h {
            None
        } else if mw == doc.work_w && mh == doc.work_h {
            Some(doc.work_rgb.clone())
        } else {
            Some(resize_rgb8(&doc.work_rgb, doc.work_w, doc.work_h, mw, mh)?)
        };
        let base_rgb = owned_rgb.as_deref().unwrap_or(&doc.preview_rgb);
        let mut out = vec![0u8; base_rgb.len()];
        out.par_chunks_mut(3).enumerate().for_each(|(i, dst)| {
            let a = mask[i] as f32 / 255.0;
            let b = i * 3;
            let r0 = base_rgb[b] as f32;
            let g0 = base_rgb[b + 1] as f32;
            let b0 = base_rgb[b + 2] as f32;
            let dim = 0.36 + 0.64 * a;
            let overlay = a * 0.42;
            dst[0] = (r0 * dim * (1.0 - overlay) + 255.0 * overlay).clamp(0.0, 255.0) as u8;
            dst[1] = (g0 * dim * (1.0 - overlay) + 64.0 * overlay).clamp(0.0, 255.0) as u8;
            dst[2] = (b0 * dim * (1.0 - overlay) + 104.0 * overlay).clamp(0.0, 255.0) as u8;
        });
        Ok((out, mw, mh))
    }
}
