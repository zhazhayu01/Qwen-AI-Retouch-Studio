use image::{GrayImage, RgbaImage};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::Notify;

use crate::comfy_client::ComfyClient;
use crate::queue::TaskQueueStore;
use crate::samples::SampleStore;
use crate::sd_client::{HealthStatus, ImgGenRequest, SdClient, SdJobState};
use crate::seg::{SegConfig, SegManager};
use crate::settings_store::{settings_file_path, ui_sync_file_path, StudioSettings, UiSyncState};

#[derive(Clone)]
pub enum InferenceBackend {
    ComfyUi(ComfyClient),
    SdServer(SdClient),
}

impl InferenceBackend {
    pub fn name(&self) -> &'static str {
        match self {
            Self::ComfyUi(_) => "comfyui",
            Self::SdServer(_) => "sd_server",
        }
    }

    pub async fn health(&self) -> Result<HealthStatus, String> {
        match self {
            Self::ComfyUi(c) => c.check_health().await,
            Self::SdServer(s) => s.models_status().await,
        }
    }

    pub async fn submit_img_gen(&self, req: &ImgGenRequest) -> Result<String, String> {
        match self {
            Self::ComfyUi(c) => c.submit_img_gen(req).await,
            Self::SdServer(s) => s.submit_img_gen(req).await,
        }
    }

    pub async fn get_job(&self, job_id: &str) -> Result<SdJobState, String> {
        match self {
            Self::ComfyUi(c) => c.get_job(job_id).await,
            Self::SdServer(s) => s.get_job(job_id).await,
        }
    }

    pub async fn generate_fg_mask(
        &self,
        image_png: Vec<u8>,
        matting_model: &str,
    ) -> Result<Vec<u8>, String> {
        match self {
            Self::ComfyUi(c) => c.generate_fg_mask(image_png, matting_model).await,
            Self::SdServer(_) => Err("前景预抠功能需要 ComfyUI 引擎".to_string()),
        }
    }

    pub async fn segment_point(
        &self,
        image_png: Vec<u8>,
        x: i32,
        y: i32,
    ) -> Result<Vec<u8>, String> {
        match self {
            Self::ComfyUi(c) => c.segment_point(image_png, x, y).await,
            Self::SdServer(_) => Err("点选语义分割功能需要 ComfyUI 引擎".to_string()),
        }
    }

    pub async fn upload_seg_image(
        &self,
        filename: &str,
        png_bytes: Vec<u8>,
    ) -> Result<String, String> {
        match self {
            Self::ComfyUi(c) => c.upload_seg_image(filename, png_bytes).await,
            Self::SdServer(_) => Err("语义选区功能需要 ComfyUI 引擎".to_string()),
        }
    }

    pub async fn segment_text(
        &self,
        uploaded_image_name: &str,
        text_prompt: &str,
        threshold: f32,
        refine_iterations: u32,
        use_vitmatte: bool,
    ) -> Result<Vec<u8>, String> {
        match self {
            Self::ComfyUi(c) => {
                c.segment_text(
                    uploaded_image_name,
                    text_prompt,
                    threshold,
                    refine_iterations,
                    use_vitmatte,
                )
                .await
            }
            Self::SdServer(_) => Err("语义选区功能需要 ComfyUI 引擎".to_string()),
        }
    }

    pub async fn segment_points(
        &self,
        uploaded_image_name: &str,
        positive: &[(i32, i32)],
        negative: &[(i32, i32)],
        threshold: f32,
        refine_iterations: u32,
        use_vitmatte: bool,
    ) -> Result<Vec<u8>, String> {
        match self {
            Self::ComfyUi(c) => {
                c.segment_points(
                    uploaded_image_name,
                    positive,
                    negative,
                    threshold,
                    refine_iterations,
                    use_vitmatte,
                )
                .await
            }
            Self::SdServer(_) => Err("点选分割功能需要 ComfyUI 引擎".to_string()),
        }
    }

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
        match self {
            Self::ComfyUi(c) => {
                c.segment_bbox(
                    uploaded_image_name,
                    x,
                    y,
                    w,
                    h,
                    threshold,
                    refine_iterations,
                    use_vitmatte,
                )
                .await
            }
            Self::SdServer(_) => Err("框选吸附功能需要 ComfyUI 引擎".to_string()),
        }
    }

    pub async fn cancel_job(&self, job_id: &str) -> Result<(), String> {
        match self {
            Self::ComfyUi(c) => c.cancel_job(job_id).await,
            Self::SdServer(s) => s.cancel_job(job_id).await,
        }
    }

    pub async fn has_vosr2(&self) -> bool {
        match self {
            Self::ComfyUi(c) => c.has_vosr2().await,
            Self::SdServer(_) => false,
        }
    }

    pub async fn wait_for_update(&self, job_id: &str, max_wait: Duration) {
        match self {
            Self::ComfyUi(c) => c.wait_for_update(job_id, max_wait).await,
            Self::SdServer(_) => tokio::time::sleep(max_wait).await,
        }
    }

    pub fn take_node_timings(&self, job_id: &str) -> Option<String> {
        match self {
            Self::ComfyUi(c) => c.take_node_timings_summary(job_id),
            Self::SdServer(_) => None,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct AppConfig {
    #[serde(default)]
    pub server: ServerConfig,
    #[serde(default)]
    pub backend: BackendConfig,
    #[serde(default)]
    pub comfyui: ComfyUiConfig,
    #[serde(default)]
    pub sd_server: SdServerConfig,
    #[serde(default)]
    pub loras: LorasConfig,
    #[serde(default)]
    pub defaults: DefaultsConfig,
    #[serde(default)]
    pub segmentation: SegConfig,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct BackendConfig {
    #[serde(default = "default_engine")]
    pub engine: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ComfyUiConfig {
    #[serde(default = "default_comfy_base_url")]
    pub base_url: String,
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,
    #[serde(default = "default_comfy_unet")]
    pub unet_name: String,
    #[serde(default = "default_comfy_turbo_unet")]
    pub turbo_unet_name: String,
    #[serde(default = "default_comfy_clip")]
    pub clip_name: String,
    #[serde(default = "default_comfy_vae")]
    pub vae_name: String,
    #[serde(default = "default_comfy_vae_fallback")]
    pub vae_fallback_name: String,
    #[serde(default = "default_comfy_sam3_ckpt")]
    pub sam3_ckpt: String,
    #[serde(default = "default_comfy_cache_device")]
    pub cache_device: String,
    #[serde(default = "default_comfy_cache_dtype")]
    pub cache_dtype: String,
    #[serde(default = "default_comfy_max_infer_mp")]
    pub max_infer_mp: f32,
    #[serde(default = "default_comfy_encoder_mode")]
    pub encoder_mode: String, // "auto" | "goohai" | "native"
    #[serde(default = "default_vosr2_model")]
    pub vosr2_model: String,
    #[serde(default = "default_vosr2_dtype")]
    pub vosr2_dtype: String,
    #[serde(default = "default_vosr2_color_alignment")]
    pub vosr2_color_alignment: String,
    #[serde(default = "default_vosr2_tile_size")]
    pub vosr2_tile_size: u32,
    #[serde(default = "default_vosr2_tile_overlap")]
    pub vosr2_tile_overlap: u32,
    #[serde(default = "default_vosr2_vae_tile_size")]
    pub vosr2_vae_tile_size: u32,
    #[serde(default = "default_vosr2_vae_tile_overlap")]
    pub vosr2_vae_tile_overlap: u32,
    #[serde(default = "default_vosr2_max_side")]
    pub vosr2_max_side: u32,
    #[serde(default = "default_vosr2_max_mp")]
    pub vosr2_max_mp: f32,
    #[serde(default = "default_vosr2_trigger_ratio")]
    pub vosr2_trigger_ratio: f32,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ServerConfig {
    #[serde(default = "default_host")]
    pub host: String,
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default = "default_undo_budget_mb")]
    pub undo_budget_mb: usize,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SdServerConfig {
    #[serde(default = "default_sd_base_url")]
    pub base_url: String,
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct LorasConfig {
    #[serde(default = "default_distill_lora")]
    pub distill_lora: String,
    #[serde(default = "default_remove_fast_lora")]
    pub remove_fast_lora: String,
    #[serde(default = "default_remove_base_lora")]
    pub remove_base_lora: String,
    #[serde(default = "default_goohai_remove_lora")]
    pub goohai_remove_lora: String,
    #[serde(default = "default_goohai_consistency_lora")]
    pub goohai_consistency_lora: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct DefaultsConfig {
    #[serde(default = "default_erase_engine")]
    pub erase_engine: String, // "goohai" | "pruna"
    #[serde(default = "default_mask_render_mode")]
    pub mask_render_mode: String,
    #[serde(default = "default_fast_steps")]
    pub fast_steps: u32,
    #[serde(default = "default_precision_steps")]
    pub precision_steps: u32,
    #[serde(default = "default_fast_cfg")]
    pub fast_cfg: f32,
    #[serde(default = "default_precision_cfg")]
    pub precision_cfg: f32,
    #[serde(default = "default_fast_erase_weight")]
    pub fast_erase_weight: f32,
    #[serde(default = "default_precision_erase_weight")]
    pub precision_erase_weight: f32,
    #[serde(default = "default_enable_consistency_lora")]
    pub enable_consistency_lora: bool,
    #[serde(default = "default_consistency_weight_fast")]
    pub consistency_weight_fast: f32,
    #[serde(default = "default_consistency_weight_precision")]
    pub consistency_weight_precision: f32,
    #[serde(default = "default_enable_noise_mask")]
    pub enable_noise_mask: bool,
    #[serde(default = "default_noise_mask_expand_px")]
    pub noise_mask_expand_px: u32,
    #[serde(default = "default_noise_mask_feather_px")]
    pub noise_mask_feather_px: u32,
    #[serde(default = "default_color_restore_strength")]
    pub color_restore_strength: f32,
    #[serde(default = "default_enable_hd_restore")]
    pub enable_hd_restore: bool,
    #[serde(default = "default_min_crop_size")]
    pub min_crop_size: u32,
    #[serde(default = "default_max_infer_size")]
    pub max_infer_size: u32,
    #[serde(default = "default_context_multiplier")]
    pub context_multiplier: f32,
    #[serde(default = "default_dilate_px")]
    pub dilate_px: u32,
    #[serde(default = "default_stroke_w")]
    pub stroke_w: u32,
    #[serde(default = "default_feather_px")]
    pub feather_px: u32,
    #[serde(default = "default_turbo_custom_sigmas")]
    pub turbo_custom_sigmas: Option<Vec<f32>>,
    #[serde(default = "default_fast_custom_sigmas")]
    pub fast_custom_sigmas: Option<Vec<f32>>,
    #[serde(default)]
    pub custom_sigmas: Option<Vec<f32>>,
}

fn default_host() -> String {
    "0.0.0.0".to_string()
}
fn default_port() -> u16 {
    3000
}
fn default_undo_budget_mb() -> usize {
    4096
}
fn default_sd_base_url() -> String {
    "http://127.0.0.1:8080".to_string()
}
fn default_timeout_secs() -> u64 {
    300
}
fn default_distill_lora() -> String {
    "P-Q-Image-2.1.safetensors".to_string()
}
fn default_remove_fast_lora() -> String {
    "P-Q-Image-2.1-Remove-Object-6step.safetensors".to_string()
}
fn default_remove_base_lora() -> String {
    "P-Q-Image-2.1-Remove-Object-Base.safetensors".to_string()
}
fn default_goohai_remove_lora() -> String {
    "Qwen2.1_万物移除Remove_GH.safetensors".to_string()
}
fn default_goohai_consistency_lora() -> String {
    "Qwen2.1 一致性无偏移_GH_V1.0.safetensors".to_string()
}
fn default_erase_engine() -> String {
    "goohai".to_string()
}
fn default_mask_render_mode() -> String {
    "green_fill".to_string()
}
fn default_fast_steps() -> u32 {
    6
}
fn default_precision_steps() -> u32 {
    24
}
fn default_fast_cfg() -> f32 {
    1.0
}
fn default_precision_cfg() -> f32 {
    1.0
}
fn default_fast_erase_weight() -> f32 {
    1.0
}
fn default_precision_erase_weight() -> f32 {
    1.0
}
fn default_enable_consistency_lora() -> bool {
    true
}
fn default_consistency_weight_fast() -> f32 {
    0.48
}
fn default_consistency_weight_precision() -> f32 {
    0.48
}
fn default_enable_noise_mask() -> bool {
    false
}
fn default_noise_mask_expand_px() -> u32 {
    30
}
fn default_noise_mask_feather_px() -> u32 {
    10
}
fn default_color_restore_strength() -> f32 {
    1.0
}
fn default_enable_hd_restore() -> bool {
    true
}
fn default_min_crop_size() -> u32 {
    0
}
fn default_max_infer_size() -> u32 {
    2560
}
fn default_context_multiplier() -> f32 {
    1.4
}
fn default_dilate_px() -> u32 {
    0
}
fn default_stroke_w() -> u32 {
    4
}
fn default_feather_px() -> u32 {
    5
}
fn default_turbo_custom_sigmas() -> Option<Vec<f32>> {
    // Official Qwen-Image-2.1-Turbo 9-step ManualSigmas (exact match to GooHAI Turbo workflow)
    Some(vec![
        1.0, 0.978453, 0.954180, 0.926626, 0.895080, 0.845148, 0.704534, 0.414568, 0.150000, 0.0,
    ])
}
fn default_fast_custom_sigmas() -> Option<Vec<f32>> {
    Some(vec![
        1.0, 0.961054, 0.918949, 0.769302, 0.545554, 0.222292, 0.0,
    ])
}

fn default_engine() -> String {
    "comfyui".to_string()
}
fn default_comfy_base_url() -> String {
    "http://127.0.0.1:8188".to_string()
}
fn default_comfy_unet() -> String {
    "qwen_image_2.1_int8_convrot.safetensors".to_string()
}
fn default_comfy_turbo_unet() -> String {
    "qwen_image_2.1_turbo_int8_convrot.safetensors".to_string()
}
fn default_comfy_clip() -> String {
    "qwen3vl_8b_int8_convrot.safetensors".to_string()
}
fn default_comfy_vae() -> String {
    "qwen_image_2.1_vae_bf16.safetensors".to_string()
}
fn default_comfy_vae_fallback() -> String {
    "qwen_image_vae_fixed.safetensors".to_string()
}
fn default_comfy_sam3_ckpt() -> String {
    "sam3.1_multiplex_fp16.safetensors".to_string()
}
fn default_comfy_cache_device() -> String {
    "auto".to_string()
}
fn default_comfy_cache_dtype() -> String {
    "int8".to_string()
}
fn default_comfy_max_infer_mp() -> f32 {
    1.25
}
fn default_comfy_encoder_mode() -> String {
    "auto".to_string()
}
fn default_vosr2_model() -> String {
    "VOSR2".to_string()
}
fn default_vosr2_dtype() -> String {
    "fp16".to_string()
}
fn default_vosr2_color_alignment() -> String {
    "wavelet".to_string()
}
fn default_vosr2_tile_size() -> u32 {
    512
}
fn default_vosr2_tile_overlap() -> u32 {
    64
}
fn default_vosr2_vae_tile_size() -> u32 {
    512
}
fn default_vosr2_vae_tile_overlap() -> u32 {
    64
}
fn default_vosr2_max_side() -> u32 {
    3072
}
fn default_vosr2_max_mp() -> f32 {
    4.8
}
fn default_vosr2_trigger_ratio() -> f32 {
    1.30
}

impl Default for BackendConfig {
    fn default() -> Self {
        Self {
            engine: default_engine(),
        }
    }
}

impl Default for ComfyUiConfig {
    fn default() -> Self {
        Self {
            base_url: default_comfy_base_url(),
            timeout_secs: default_timeout_secs(),
            unet_name: default_comfy_unet(),
            turbo_unet_name: default_comfy_turbo_unet(),
            clip_name: default_comfy_clip(),
            vae_name: default_comfy_vae(),
            vae_fallback_name: default_comfy_vae_fallback(),
            sam3_ckpt: default_comfy_sam3_ckpt(),
            cache_device: default_comfy_cache_device(),
            cache_dtype: default_comfy_cache_dtype(),
            max_infer_mp: default_comfy_max_infer_mp(),
            encoder_mode: default_comfy_encoder_mode(),
            vosr2_model: default_vosr2_model(),
            vosr2_dtype: default_vosr2_dtype(),
            vosr2_color_alignment: default_vosr2_color_alignment(),
            vosr2_tile_size: default_vosr2_tile_size(),
            vosr2_tile_overlap: default_vosr2_tile_overlap(),
            vosr2_vae_tile_size: default_vosr2_vae_tile_size(),
            vosr2_vae_tile_overlap: default_vosr2_vae_tile_overlap(),
            vosr2_max_side: default_vosr2_max_side(),
            vosr2_max_mp: default_vosr2_max_mp(),
            vosr2_trigger_ratio: default_vosr2_trigger_ratio(),
        }
    }
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            host: default_host(),
            port: default_port(),
            undo_budget_mb: default_undo_budget_mb(),
        }
    }
}

impl Default for SdServerConfig {
    fn default() -> Self {
        Self {
            base_url: default_sd_base_url(),
            timeout_secs: default_timeout_secs(),
        }
    }
}

impl Default for LorasConfig {
    fn default() -> Self {
        Self {
            distill_lora: default_distill_lora(),
            remove_fast_lora: default_remove_fast_lora(),
            remove_base_lora: default_remove_base_lora(),
            goohai_remove_lora: default_goohai_remove_lora(),
            goohai_consistency_lora: default_goohai_consistency_lora(),
        }
    }
}

impl Default for DefaultsConfig {
    fn default() -> Self {
        Self {
            erase_engine: default_erase_engine(),
            mask_render_mode: default_mask_render_mode(),
            fast_steps: default_fast_steps(),
            precision_steps: default_precision_steps(),
            fast_cfg: default_fast_cfg(),
            precision_cfg: default_precision_cfg(),
            fast_erase_weight: default_fast_erase_weight(),
            precision_erase_weight: default_precision_erase_weight(),
            enable_consistency_lora: default_enable_consistency_lora(),
            consistency_weight_fast: default_consistency_weight_fast(),
            consistency_weight_precision: default_consistency_weight_precision(),
            enable_noise_mask: default_enable_noise_mask(),
            noise_mask_expand_px: default_noise_mask_expand_px(),
            noise_mask_feather_px: default_noise_mask_feather_px(),
            color_restore_strength: default_color_restore_strength(),
            enable_hd_restore: default_enable_hd_restore(),
            min_crop_size: default_min_crop_size(),
            max_infer_size: default_max_infer_size(),
            context_multiplier: default_context_multiplier(),
            dilate_px: default_dilate_px(),
            stroke_w: default_stroke_w(),
            feather_px: default_feather_px(),
            turbo_custom_sigmas: default_turbo_custom_sigmas(),
            fast_custom_sigmas: default_fast_custom_sigmas(),
            custom_sigmas: None,
        }
    }
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            server: ServerConfig::default(),
            backend: BackendConfig::default(),
            comfyui: ComfyUiConfig::default(),
            sd_server: SdServerConfig::default(),
            loras: LorasConfig::default(),
            defaults: DefaultsConfig::default(),
            segmentation: SegConfig::default(),
        }
    }
}

impl AppConfig {
    pub fn load(path: &str) -> Self {
        match fs::read_to_string(path) {
            Ok(content) => match toml::from_str::<AppConfig>(&content) {
                Ok(cfg) => cfg,
                Err(err) => {
                    eprintln!("[WARN] Failed to parse {}: {}. Using defaults.", path, err);
                    Self::default()
                }
            },
            Err(_) => {
                eprintln!("[INFO] {} not found. Using default configuration.", path);
                Self::default()
            }
        }
    }
}

pub struct SessionState {
    pub original_icc: Option<Vec<u8>>,
    pub original_exif: Option<Vec<u8>>,
    pub original_proxy_jpeg: Option<Vec<u8>>,
    pub cached_proxy_jpeg: Option<Vec<u8>>,
    pub master_image: RgbaImage,
    pub undo_stack: VecDeque<RgbaImage>,
    pub redo_stack: VecDeque<RgbaImage>,
    pub undo_bytes: usize,
    pub redo_bytes: usize,
    pub undo_budget_bytes: usize,
    pub max_undo_steps: usize,
    pub saved_mask_png: Option<Vec<u8>>,
    pub last_patch_rgba: Option<RgbaImage>,
}

impl SessionState {
    pub fn new(
        master_image: RgbaImage,
        original_icc: Option<Vec<u8>>,
        original_exif: Option<Vec<u8>>,
        original_proxy_jpeg: Option<Vec<u8>>,
        undo_budget_mb: usize,
        max_undo_steps: usize,
    ) -> Self {
        let initial_proxy = original_proxy_jpeg.clone();
        Self {
            original_icc,
            original_exif,
            original_proxy_jpeg,
            cached_proxy_jpeg: initial_proxy,
            master_image,
            undo_stack: VecDeque::new(),
            redo_stack: VecDeque::new(),
            undo_bytes: 0,
            redo_bytes: 0,
            undo_budget_bytes: undo_budget_mb.saturating_mul(1024 * 1024),
            max_undo_steps: max_undo_steps.max(5),
            saved_mask_png: None,
            last_patch_rgba: None,
        }
    }

    pub fn invalidate_proxy_cache(&mut self) {
        self.cached_proxy_jpeg = None;
    }

    #[inline]
    pub fn image_bytes(img: &RgbaImage) -> usize {
        (img.width() as usize)
            .saturating_mul(img.height() as usize)
            .saturating_mul(4)
    }

    pub fn push_undo(&mut self, frame: RgbaImage) {
        self.clear_redo();
        self.push_undo_keep_redo(frame);
    }

    pub fn push_undo_keep_redo(&mut self, frame: RgbaImage) {
        if self.undo_budget_bytes == 0 {
            return;
        }
        let bytes = Self::image_bytes(&frame);
        self.undo_stack.push_back(frame);
        self.undo_bytes = self.undo_bytes.saturating_add(bytes);

        while (self.undo_bytes > self.undo_budget_bytes || self.undo_stack.len() > self.max_undo_steps)
            && self.undo_stack.len() > 1
        {
            if let Some(evicted) = self.undo_stack.pop_front() {
                self.undo_bytes = self.undo_bytes.saturating_sub(Self::image_bytes(&evicted));
            }
        }
    }

    pub fn pop_undo(&mut self) -> Option<RgbaImage> {
        let frame = self.undo_stack.pop_back()?;
        self.undo_bytes = self.undo_bytes.saturating_sub(Self::image_bytes(&frame));
        Some(frame)
    }

    pub fn push_redo(&mut self, frame: RgbaImage) {
        if self.undo_budget_bytes == 0 {
            return;
        }
        let bytes = Self::image_bytes(&frame);
        self.redo_stack.push_back(frame);
        self.redo_bytes = self.redo_bytes.saturating_add(bytes);
        while (self.redo_bytes > self.undo_budget_bytes / 2
            || self.redo_stack.len() > self.max_undo_steps)
            && self.redo_stack.len() > 1
        {
            if let Some(evicted) = self.redo_stack.pop_front() {
                self.redo_bytes = self.redo_bytes.saturating_sub(Self::image_bytes(&evicted));
            }
        }
    }

    pub fn pop_redo(&mut self) -> Option<RgbaImage> {
        let frame = self.redo_stack.pop_back()?;
        self.redo_bytes = self.redo_bytes.saturating_sub(Self::image_bytes(&frame));
        Some(frame)
    }

    pub fn clear_redo(&mut self) {
        self.redo_stack.clear();
        self.redo_bytes = 0;
    }

    pub fn undo_count(&self) -> usize {
        self.undo_stack.len()
    }

    pub fn redo_count(&self) -> usize {
        self.redo_stack.len()
    }

    pub fn total_cache_bytes(&self) -> usize {
        self.undo_bytes + self.redo_bytes
    }

    pub fn trim_history(&mut self) -> usize {
        let freed = self.undo_bytes + self.redo_bytes;
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.undo_bytes = 0;
        self.redo_bytes = 0;
        freed
    }
}

pub struct PendingJob {
    pub session_id: String,
    pub task_type: String, // "erase" | "local_edit" | "flatten_bg" | "harmonize"
    pub protect_foreground: bool,
    pub core_erode_px: u32,
    pub has_custom_fg_mask: bool,
    pub crop_x: u32,
    pub crop_y: u32,
    pub crop_w: u32,
    pub crop_h: u32,
    pub infer_w: u32,
    pub infer_h: u32,
    pub pad_right: u32,
    pub pad_bottom: u32,
    pub original_crop: RgbaImage,
    pub full_crop_mask: GrayImage,
    pub is_native_1to1: bool,
    pub scale_mode: String,
    pub mask_render_mode: String,
    pub dilate_px: u32,
    pub stroke_w: u32,
    pub feather_px: u32,
    pub feather_mode: String, // "pct" | "px"
    pub preserve_grain: bool,
    pub color_restore_strength: f32,
    pub hd_restored: bool,
    pub hd_target_w: u32,
    pub hd_target_h: u32,
    pub prep_ms: u64,
    pub upload_submit_ms: u64,
    pub started_at: Instant,
}

#[derive(Debug, Clone, Serialize)]
pub struct JobTelemetry {
    pub crop_w: u32,
    pub crop_h: u32,
    pub is_native_1to1: bool,
    pub scale_mode: String,
    pub elapsed_ms: u64,
    pub undo_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_type: Option<String>,
}

pub struct AppState {
    pub config: AppConfig,
    pub backend: RwLock<InferenceBackend>,
    pub settings: RwLock<StudioSettings>,
    pub ui_sync: RwLock<UiSyncState>,
    pub samples: Mutex<SampleStore>,
    pub queue: Mutex<TaskQueueStore>,
    pub queue_notify: Arc<Notify>,
    pub sessions: RwLock<HashMap<String, Arc<Mutex<SessionState>>>>,
    pub pending_jobs: Mutex<HashMap<String, PendingJob>>,
    pub completed_jobs: Mutex<HashMap<String, JobTelemetry>>,
    pub seg: Arc<SegManager>,
}

impl AppState {
    pub fn new(config: AppConfig) -> Self {
        let seg = SegManager::new(config.segmentation.clone());
        let settings = StudioSettings::load_or_init(&settings_file_path(), &config);
        let ui_sync = UiSyncState::load_or_init(&ui_sync_file_path());
        let mut comfy_cfg = config.comfyui.clone();
        if !settings.backend.comfyui_url.trim().is_empty() {
            comfy_cfg.base_url = settings.backend.comfyui_url.clone();
        }
        comfy_cfg.timeout_secs = settings.backend.inference_timeout_secs.max(15);

        let backend = if config.backend.engine.eq_ignore_ascii_case("sd_server") {
            InferenceBackend::SdServer(SdClient::new(
                &config.sd_server.base_url,
                settings.backend.inference_timeout_secs.max(15),
            ))
        } else {
            InferenceBackend::ComfyUi(ComfyClient::new(comfy_cfg))
        };
        Self {
            config,
            backend: RwLock::new(backend),
            settings: RwLock::new(settings),
            ui_sync: RwLock::new(ui_sync),
            samples: Mutex::new(SampleStore::load_or_init()),
            queue: Mutex::new(TaskQueueStore::new()),
            queue_notify: Arc::new(Notify::new()),
            sessions: RwLock::new(HashMap::new()),
            pending_jobs: Mutex::new(HashMap::new()),
            completed_jobs: Mutex::new(HashMap::new()),
            seg,
        }
    }

    pub fn get_backend(&self) -> InferenceBackend {
        self.backend
            .read()
            .expect("backend rwlock poisoned")
            .clone()
    }

    pub fn reload_backend(&self, comfyui_url: &str, timeout_secs: u64) {
        let mut comfy_cfg = self.config.comfyui.clone();
        if !comfyui_url.trim().is_empty() {
            comfy_cfg.base_url = comfyui_url.trim().to_string();
        }
        comfy_cfg.timeout_secs = timeout_secs.max(15);
        let new_backend = if self.config.backend.engine.eq_ignore_ascii_case("sd_server") {
            InferenceBackend::SdServer(SdClient::new(
                &self.config.sd_server.base_url,
                timeout_secs.max(15),
            ))
        } else {
            InferenceBackend::ComfyUi(ComfyClient::new(comfy_cfg))
        };
        if let Ok(mut guard) = self.backend.write() {
            *guard = new_backend;
        }
    }

    pub fn get_session(&self, session_id: &str) -> Option<Arc<Mutex<SessionState>>> {
        let map = self.sessions.read().ok()?;
        map.get(session_id).cloned()
    }
}
