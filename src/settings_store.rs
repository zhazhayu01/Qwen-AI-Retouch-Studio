use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::state::AppConfig;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromptPreset {
    pub id: String,
    pub title: String,
    /// "remove" | "edit" | "color"
    pub category: String,
    pub prompt: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackendRuntimeSettings {
    pub rust_url: String,
    pub comfyui_url: String,
    pub max_undo_steps: usize,
    pub inference_timeout_secs: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PsSyncSettings {
    pub non_destructive: bool,
    pub auto_sync_selection: bool,
    pub cache_dir: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SamplePredictSettings {
    pub auto_predict_on_import: bool,
    pub seasonal_new_boost: bool,
    pub skin_protect_priority: bool,
    pub default_color_strength: u32,
    pub default_skin_protect: u32,
    pub min_predict_threshold: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StudioSettings {
    pub backend: BackendRuntimeSettings,
    pub ps_sync: PsSyncSettings,
    pub sample_predict: SamplePredictSettings,
    pub presets: Vec<PromptPreset>,
    pub shortcuts: HashMap<String, String>,
}

pub fn default_presets() -> Vec<PromptPreset> {
    vec![
        PromptPreset {
            id: "preset_remove_passerby".to_string(),
            title: "路人杂物无痕擦除".to_string(),
            category: "remove".to_string(),
            prompt: "移除遮罩内的路人与杂物，保持海岸木栈道透视与自然阳光阴影一致，禁止生成额外人物。".to_string(),
        },
        PromptPreset {
            id: "preset_remove_hair_wrinkle".to_string(),
            title: "发丝 / 服装褶皱修复".to_string(),
            category: "remove".to_string(),
            prompt: "清理脸颊与背景中的杂乱飞发，平整礼服与亚麻长裙的僵硬折痕，保留织物纤维细节。".to_string(),
        },
        PromptPreset {
            id: "preset_edit_neutral_skin".to_string(),
            title: "质感中性灰磨皮".to_string(),
            category: "edit".to_string(),
            prompt: "均匀面部高光与阴影过渡，保留真实皮肤毛孔纹理与自然五官立体感，避免塑料感。".to_string(),
        },
        PromptPreset {
            id: "preset_edit_sunset_rim".to_string(),
            title: "日落暖调补光".to_string(),
            category: "edit".to_string(),
            prompt: "增强人物面部与发丝边缘的日落逆光暖金轮廓光，保持真实皮肤毛孔质感与自然光比。".to_string(),
        },
    ]
}

pub fn default_shortcuts() -> HashMap<String, String> {
    let pairs = [
        ("brush", "B"),
        ("erase", "⌥ / E"),
        ("brush_size", "[ / ]"),
        ("rect", "M"),
        ("lasso", "L"),
        ("wand", "W"),
        ("rmbg", "R"),
        ("undo_redo", "⌘Z / ⇧⌘Z"),
        ("compare", "\\"),
        ("enqueue", "Return"),
        ("prev_next", "← / →"),
        ("grid", "G"),
        ("mark_done", "K"),
    ];
    pairs
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

impl StudioSettings {
    pub fn default_from_config(cfg: &AppConfig) -> Self {
        let port = cfg.server.port;
        Self {
            backend: BackendRuntimeSettings {
                rust_url: format!("http://127.0.0.1:{}", port),
                comfyui_url: cfg.comfyui.base_url.clone(),
                max_undo_steps: 50,
                inference_timeout_secs: cfg.comfyui.timeout_secs.clamp(15, 300),
            },
            ps_sync: PsSyncSettings {
                non_destructive: true,
                auto_sync_selection: true,
                cache_dir: "data/cache".to_string(),
            },
            sample_predict: SamplePredictSettings {
                auto_predict_on_import: true,
                seasonal_new_boost: true,
                skin_protect_priority: true,
                default_color_strength: 78,
                default_skin_protect: 85,
                min_predict_threshold: 75,
            },
            presets: default_presets(),
            shortcuts: default_shortcuts(),
        }
    }

    pub fn load_or_init(path: &Path, cfg: &AppConfig) -> Self {
        if let Ok(raw) = fs::read_to_string(path) {
            if let Ok(mut parsed) = serde_json::from_str::<StudioSettings>(&raw) {
                if parsed.presets.is_empty() {
                    parsed.presets = default_presets();
                }
                if parsed.shortcuts.is_empty() {
                    parsed.shortcuts = default_shortcuts();
                }
                return parsed;
            }
        }
        let defaults = Self::default_from_config(cfg);
        let _ = defaults.save(path);
        defaults
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("创建配置目录失败: {}", e))?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| format!("序列化配置失败: {}", e))?;
        fs::write(path, json).map_err(|e| format!("写入配置文件失败: {}", e))
    }
}

pub fn settings_file_path() -> PathBuf {
    PathBuf::from("data").join("settings.json")
}

// ==================== Multi-Client Shared UI Sync State (PS Lite <-> Web) ====================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncPreset {
    pub id: String,
    pub name: String,
    #[serde(default = "default_preset_icon")]
    pub icon: String,
    #[serde(rename = "taskType", default = "default_preset_task_type")]
    pub task_type: String,
    #[serde(default)]
    pub builtin: bool,
    #[serde(default)]
    pub template: String,
}

fn default_preset_icon() -> String {
    "spark".to_string()
}
fn default_preset_task_type() -> String {
    "local_edit".to_string()
}

pub fn default_sync_presets() -> Vec<SyncPreset> {
    vec![
        SyncPreset {
            id: "erase".to_string(),
            name: "智能消除".to_string(),
            icon: "erase".to_string(),
            task_type: "erase".to_string(),
            builtin: true,
            template: "{tweak}".to_string(),
        },
        SyncPreset {
            id: "wrinkle".to_string(),
            name: "去背景褶皱".to_string(),
            icon: "wrinkle".to_string(),
            task_type: "local_edit".to_string(),
            builtin: true,
            template: "平滑去除选区背景纸的褶皱、折痕与杂物，保持自然棚拍光影过渡与周围墙面材质一致{tweak}".to_string(),
        },
        SyncPreset {
            id: "hair".to_string(),
            name: "发丝补全".to_string(),
            icon: "hair".to_string(),
            task_type: "local_edit".to_string(),
            builtin: true,
            template: "自然补全并顺理边缘碎发与发丝轮廓，保持发色质感与背景柔和融合{tweak}".to_string(),
        },
        SyncPreset {
            id: "cloth".to_string(),
            name: "服装平整".to_string(),
            icon: "cloth".to_string(),
            task_type: "local_edit".to_string(),
            builtin: true,
            template: "自然抚平衣物褶皱与多余折痕，严格保留布料原始纹理、图案与缝线结构{tweak}".to_string(),
        },
        SyncPreset {
            id: "light".to_string(),
            name: "光影重塑".to_string(),
            icon: "light".to_string(),
            task_type: "local_edit".to_string(),
            builtin: true,
            template: "柔和重塑选区人物与环境的棚拍光影层次，保持真实皮肤纹理与自然色调{tweak}".to_string(),
        },
        SyncPreset {
            id: "bg".to_string(),
            name: "智能换底".to_string(),
            icon: "bg".to_string(),
            task_type: "local_edit".to_string(),
            builtin: true,
            template: "将背景干净替换为简洁高级的棚拍纯色背景，保留边缘发丝过渡与真实接触阴影{tweak}".to_string(),
        },
    ]
}

fn default_sync_version() -> u32 {
    4
}
fn default_sync_tab() -> String {
    "standard".to_string()
}
fn default_sync_preset_id() -> String {
    "erase".to_string()
}
fn default_sync_mode() -> String {
    "fast".to_string()
}
fn default_sync_erase_strength() -> u32 {
    100
}
fn default_sync_consistency() -> u32 {
    48
}
fn default_sync_feather() -> u32 {
    8
}
fn default_sync_true() -> bool {
    true
}
fn default_sync_engine() -> String {
    "goohai".to_string()
}
fn default_sync_ctx() -> f32 {
    1.4
}
fn default_sync_max_infer() -> u32 {
    1536
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UiSyncState {
    #[serde(default = "default_sync_version")]
    pub state_version: u32,
    #[serde(default)]
    pub updated_at: u64,
    #[serde(default = "default_sync_tab")]
    pub active_tab: String,
    #[serde(default = "default_sync_preset_id")]
    pub active_preset_id: String,
    #[serde(default = "default_sync_mode")]
    pub mode: String,
    #[serde(default = "default_sync_erase_strength")]
    pub erase_strength: u32,
    #[serde(default = "default_sync_consistency")]
    pub consistency_lock: u32,
    #[serde(default = "default_sync_feather")]
    pub feather_px: u32,
    #[serde(default = "default_sync_true")]
    pub color_restore: bool,
    #[serde(default)]
    pub auto_mask: bool,
    #[serde(default = "default_sync_engine")]
    pub erase_engine: String,
    #[serde(default = "default_sync_ctx")]
    pub context_multiplier: f32,
    #[serde(default = "default_sync_max_infer")]
    pub max_infer_size: u32,
    #[serde(default)]
    pub fill_mask_holes: bool,
    #[serde(default = "default_sync_true")]
    pub hd_restore: bool,
    #[serde(default = "default_sync_true")]
    pub merge_history: bool,
    #[serde(default = "default_sync_true")]
    pub smart_object: bool,
    #[serde(default = "default_sync_true")]
    pub preserve_grain: bool,
    #[serde(default = "default_sync_presets")]
    pub presets: Vec<SyncPreset>,
}

impl Default for UiSyncState {
    fn default() -> Self {
        Self {
            state_version: default_sync_version(),
            updated_at: 0,
            active_tab: default_sync_tab(),
            active_preset_id: default_sync_preset_id(),
            mode: default_sync_mode(),
            erase_strength: default_sync_erase_strength(),
            consistency_lock: default_sync_consistency(),
            feather_px: default_sync_feather(),
            color_restore: true,
            auto_mask: false,
            erase_engine: default_sync_engine(),
            context_multiplier: default_sync_ctx(),
            max_infer_size: default_sync_max_infer(),
            fill_mask_holes: false,
            hd_restore: true,
            merge_history: true,
            smart_object: true,
            preserve_grain: true,
            presets: default_sync_presets(),
        }
    }
}

impl UiSyncState {
    pub fn sanitize(&mut self) {
        if self.active_tab != "freeform" {
            self.active_tab = "standard".to_string();
        }
        if self.mode != "precision" {
            self.mode = "fast".to_string();
        }
        if self.erase_engine != "pruna" {
            self.erase_engine = "goohai".to_string();
        }
        self.erase_strength = self.erase_strength.min(100);
        self.consistency_lock = self.consistency_lock.min(100);
        self.feather_px = self.feather_px.min(50);
        self.context_multiplier = ((self.context_multiplier.clamp(1.0, 2.5) * 10.0).round()) / 10.0;
        let snapped = ((self.max_infer_size.clamp(768, 2560) + 16) / 32) * 32;
        self.max_infer_size = snapped.clamp(768, 2560);
        if self.presets.is_empty() {
            self.presets = default_sync_presets();
        }
        if !self.presets.iter().any(|p| p.id == self.active_preset_id) {
            self.active_preset_id = self.presets[0].id.clone();
        }
        if self.state_version < 4 {
            self.state_version = 4;
        }
    }

    pub fn load_or_init(path: &Path) -> Self {
        if let Ok(raw) = fs::read_to_string(path) {
            if let Ok(mut parsed) = serde_json::from_str::<UiSyncState>(&raw) {
                parsed.sanitize();
                return parsed;
            }
        }
        Self::default()
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("创建同步目录失败: {}", e))?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| format!("序列化多端同步配置失败: {}", e))?;
        fs::write(path, json).map_err(|e| format!("写入多端同步配置失败: {}", e))
    }
}

pub fn ui_sync_file_path() -> PathBuf {
    PathBuf::from("data").join("ui_sync.json")
}

pub fn dir_size_bytes(dir: &Path) -> u64 {
    let mut total = 0u64;
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                total = total.saturating_add(dir_size_bytes(&p));
            } else if let Ok(meta) = entry.metadata() {
                total = total.saturating_add(meta.len());
            }
        }
    }
    total
}

pub fn clear_dir_contents(dir: &Path) -> u64 {
    let before = dir_size_bytes(dir);
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                let _ = fs::remove_dir_all(&p);
            } else {
                let _ = fs::remove_file(&p);
            }
        }
    }
    before
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{} B", bytes)
    }
}
