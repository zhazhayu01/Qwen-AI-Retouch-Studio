use image::codecs::jpeg::JpegEncoder;
use image::imageops::{resize, FilterType};
use image::{Rgba, RgbaImage};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ColorSignature {
    /// Mean Lab-like [L (0..100), a (-128..127), b (-128..127)]
    pub mean_lab: [f32; 3],
    pub std_lab: [f32; 3],
    /// Normalized 8-bin luminance histogram (crushed shadows -> highlights)
    pub luma_hist: [f32; 8],
    /// Normalized 12-bin chroma-weighted hue histogram
    pub hue_hist: [f32; 12],
    /// Warmth index (positive = warm amber/gold, negative = cool cyan/blue)
    pub warmth: f32,
    /// Mean chroma / saturation in [0..1]
    pub saturation: f32,
    /// Highlight-shadow contrast in [0..1]
    pub contrast: f32,
    /// Estimated fraction of skin-tone pixels in [0..1]
    pub skin_ratio: f32,
    /// High-key / backlight highlight energy in [0..1]
    pub backlight_score: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SampleItem {
    pub id: String,
    pub title: String,
    /// "new" | "regular" | "archive" | "draft"
    pub category: String,
    pub stage: String,
    pub scene: String,
    pub note: String,
    pub pinned: bool,
    pub usage_count: u64,
    pub filename: String,
    pub created_at: u64,
    pub signature: ColorSignature,
}

#[derive(Debug, Clone, Serialize)]
pub struct SamplePrediction {
    pub id: String,
    pub title: String,
    pub category: String,
    pub stage: String,
    pub scene: String,
    pub pinned: bool,
    pub score: u32,
    pub above_threshold: bool,
    pub image_url: String,
}

pub struct SampleStore {
    root_dir: PathBuf,
    company_dir: PathBuf,
    meta_path: PathBuf,
    items: Vec<SampleItem>,
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[inline]
fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

#[inline]
fn rgb_to_lab(r: f32, g: f32, b: f32) -> [f32; 3] {
    let rl = srgb_to_linear(r);
    let gl = srgb_to_linear(g);
    let bl = srgb_to_linear(b);

    let x = (0.4124564 * rl + 0.3575761 * gl + 0.1804375 * bl) / 0.95047;
    let y = 0.2126729 * rl + 0.7151522 * gl + 0.0721750 * bl;
    let z = (0.0193339 * rl + 0.1191920 * gl + 0.9503041 * bl) / 1.08883;

    let f = |t: f32| {
        if t > 0.008856 {
            t.cbrt()
        } else {
            7.787 * t + 16.0 / 116.0
        }
    };
    let fx = f(x);
    let fy = f(y);
    let fz = f(z);
    [116.0 * fy - 16.0, 500.0 * (fx - fy), 200.0 * (fy - fz)]
}

#[inline]
fn skin_prob(r: f32, g: f32, b: f32) -> f32 {
    let y = 0.299 * r + 0.587 * g + 0.114 * b;
    let cb = 0.5 - 0.168736 * r - 0.331264 * g + 0.5 * b;
    let cr = 0.5 + 0.5 * r - 0.418688 * g - 0.081312 * b;
    let d_cb = (cb - 0.415) / 0.048;
    let d_cr = (cr - 0.595) / 0.052;
    let chroma_w = (-0.5 * (d_cb * d_cb + d_cr * d_cr)).exp();
    let lum_low = ((y - 0.18) / 0.14).clamp(0.0, 1.0);
    let lum_high = ((0.95 - y) / 0.10).clamp(0.0, 1.0);
    let rg_gate = (((r - g) - 0.015) / 0.06).clamp(0.0, 1.0);
    let gb_gate = (((g - b) - 0.01) / 0.06).clamp(0.0, 1.0);
    (chroma_w * lum_low * lum_high * rg_gate * gb_gate).clamp(0.0, 1.0)
}

pub fn extract_color_signature(img: &RgbaImage) -> ColorSignature {
    let (w, h) = img.dimensions();
    let max_side = w.max(h).max(1);
    let small = if max_side > 160 {
        let s = 160.0 / (max_side as f64);
        let nw = ((w as f64) * s).round().max(16.0) as u32;
        let nh = ((h as f64) * s).round().max(16.0) as u32;
        resize(img, nw, nh, FilterType::Triangle)
    } else {
        img.clone()
    };

    let n = (small.width() * small.height()).max(1) as f64;
    let mut sum_l = 0.0f64;
    let mut sum_a = 0.0f64;
    let mut sum_b = 0.0f64;
    let mut sum_l2 = 0.0f64;
    let mut sum_a2 = 0.0f64;
    let mut sum_b2 = 0.0f64;
    let mut luma_hist = [0.0f64; 8];
    let mut hue_hist = [0.0f64; 12];
    let mut hue_total = 0.0f64;
    let mut sat_sum = 0.0f64;
    let mut skin_sum = 0.0f64;
    let mut bright_count = 0.0f64;

    for p in small.pixels() {
        let r = p[0] as f32 / 255.0;
        let g = p[1] as f32 / 255.0;
        let b = p[2] as f32 / 255.0;
        let lab = rgb_to_lab(r, g, b);
        let (l, a, bv) = (lab[0] as f64, lab[1] as f64, lab[2] as f64);

        sum_l += l;
        sum_a += a;
        sum_b += bv;
        sum_l2 += l * l;
        sum_a2 += a * a;
        sum_b2 += bv * bv;

        let l_norm = (l / 100.0).clamp(0.0, 0.9999);
        let l_bin = (l_norm * 8.0) as usize;
        luma_hist[l_bin.min(7)] += 1.0;

        if l_norm > 0.78 {
            bright_count += 1.0;
        }

        let chroma = (a * a + bv * bv).sqrt();
        sat_sum += (chroma / 100.0).min(1.0);
        if chroma > 3.0 {
            let mut angle = bv.atan2(a); // -PI..PI
            if angle < 0.0 {
                angle += std::f64::consts::TAU;
            }
            let h_bin = ((angle / std::f64::consts::TAU) * 12.0) as usize;
            hue_hist[h_bin.min(11)] += chroma;
            hue_total += chroma;
        }

        skin_sum += skin_prob(r, g, b) as f64;
    }

    let mean_l = sum_l / n;
    let mean_a = sum_a / n;
    let mean_b = sum_b / n;
    let std_l = (sum_l2 / n - mean_l * mean_l).max(0.0).sqrt();
    let std_a = (sum_a2 / n - mean_a * mean_a).max(0.0).sqrt();
    let std_b = (sum_b2 / n - mean_b * mean_b).max(0.0).sqrt();

    let mut l_hist_f = [0.0f32; 8];
    for i in 0..8 {
        l_hist_f[i] = (luma_hist[i] / n) as f32;
    }
    let mut h_hist_f = [0.0f32; 12];
    if hue_total > 1e-6 {
        for i in 0..12 {
            h_hist_f[i] = (hue_hist[i] / hue_total) as f32;
        }
    }

    ColorSignature {
        mean_lab: [mean_l as f32, mean_a as f32, mean_b as f32],
        std_lab: [std_l as f32, std_a as f32, std_b as f32],
        luma_hist: l_hist_f,
        hue_hist: h_hist_f,
        warmth: ((mean_b * 0.75 + mean_a * 0.25) / 40.0).clamp(-1.0, 1.0) as f32,
        saturation: (sat_sum / n).clamp(0.0, 1.0) as f32,
        contrast: (std_l / 35.0).clamp(0.0, 1.0) as f32,
        skin_ratio: (skin_sum / n).clamp(0.0, 1.0) as f32,
        backlight_score: (bright_count / n).clamp(0.0, 1.0) as f32,
    }
}

pub fn describe_photo_lighting(sig: &ColorSignature) -> String {
    let tone = if sig.warmth > 0.16 {
        "暖调氛围"
    } else if sig.warmth < -0.10 {
        "清冷偏青"
    } else {
        "中性棚拍"
    };

    let light = if sig.backlight_score > 0.26 && sig.mean_lab[0] > 58.0 {
        "高光逆光"
    } else if sig.mean_lab[0] > 66.0 && sig.contrast < 0.55 {
        "清透柔光"
    } else if sig.contrast > 0.68 {
        "立体光比"
    } else {
        "柔和自然光"
    };

    let subject = if sig.skin_ratio > 0.08 {
        "人像肤色优先"
    } else {
        "环境影调均衡"
    };

    format!("{} · {} · {}", light, tone, subject)
}

fn similarity_score(photo: &ColorSignature, sample: &ColorSignature) -> f32 {
    // 1. Luminance histogram intersection (0..1)
    let mut l_inter = 0.0f32;
    for i in 0..8 {
        l_inter += photo.luma_hist[i].min(sample.luma_hist[i]);
    }
    // 2. Hue distribution cosine similarity (0..1)
    let mut dot = 0.0f32;
    let mut na = 0.0f32;
    let mut nb = 0.0f32;
    for i in 0..12 {
        dot += photo.hue_hist[i] * sample.hue_hist[i];
        na += photo.hue_hist[i] * photo.hue_hist[i];
        nb += sample.hue_hist[i] * sample.hue_hist[i];
    }
    let hue_sim = if na > 1e-6 && nb > 1e-6 {
        (dot / (na.sqrt() * nb.sqrt())).clamp(0.0, 1.0)
    } else {
        0.5
    };

    // 3. Mean Lab proximity
    let dl = (photo.mean_lab[0] - sample.mean_lab[0]).abs() / 45.0;
    let da = (photo.mean_lab[1] - sample.mean_lab[1]).abs() / 28.0;
    let db = (photo.mean_lab[2] - sample.mean_lab[2]).abs() / 32.0;
    let lab_sim = (-0.5 * (dl * dl + da * da + db * db)).exp();

    // 4. Warmth & contrast alignment
    let warm_sim = 1.0 - ((photo.warmth - sample.warmth).abs() * 0.7).min(1.0);
    let contrast_sim = 1.0 - (photo.contrast - sample.contrast).abs().min(1.0);

    let combined = 0.30 * l_inter + 0.25 * hue_sim + 0.25 * lab_sim + 0.12 * warm_sim + 0.08 * contrast_sim;
    // Map into intuitive studio match percentage range (60..98)
    (56.0 + combined * 42.0).clamp(52.0, 98.0)
}

/// Generate a smooth, realistic studio color-reference calibration image (512x384)
/// for built-in default sample pool entries so users have usable samples immediately.
fn render_seed_sample(
    top_rgb: [f32; 3],
    mid_rgb: [f32; 3],
    bot_rgb: [f32; 3],
    skin_rgb: [f32; 3],
    highlight_rgb: [f32; 3],
) -> RgbaImage {
    let (w, h) = (512u32, 384u32);
    let mut img = RgbaImage::new(w, h);
    let cx = w as f32 * 0.52;
    let cy = h as f32 * 0.48;
    let sun_x = w as f32 * 0.78;
    let sun_y = h as f32 * 0.22;

    for y in 0..h {
        let ny = y as f32 / (h - 1) as f32;
        for x in 0..w {
            let nx = x as f32 / (w - 1) as f32;

            // Background studio/scene vertical gradient
            let bg = if ny < 0.55 {
                let t = ny / 0.55;
                [
                    top_rgb[0] + (mid_rgb[0] - top_rgb[0]) * t,
                    top_rgb[1] + (mid_rgb[1] - top_rgb[1]) * t,
                    top_rgb[2] + (mid_rgb[2] - top_rgb[2]) * t,
                ]
            } else {
                let t = (ny - 0.55) / 0.45;
                [
                    mid_rgb[0] + (bot_rgb[0] - mid_rgb[0]) * t,
                    mid_rgb[1] + (bot_rgb[1] - mid_rgb[1]) * t,
                    mid_rgb[2] + (bot_rgb[2] - mid_rgb[2]) * t,
                ]
            };

            // Soft portrait silhouette & skin-tone core in center so skin-aware color matching works well
            let dx = (x as f32 - cx) / (w as f32 * 0.22);
            let dy = (y as f32 - cy) / (h as f32 * 0.34);
            let d2 = dx * dx + dy * dy;
            let skin_w = (-d2 * 1.45).exp() * 0.78;

            // Key-light / backlight glow
            let sx = (x as f32 - sun_x) / (w as f32 * 0.38);
            let sy = (y as f32 - sun_y) / (h as f32 * 0.38);
            let glow_w = (-(sx * sx + sy * sy) * 1.2).exp() * 0.55;

            // Subtle tonal vignette & wave
            let wave = ((nx * 5.0 + ny * 3.0).sin() * 0.015) as f32;

            let mut rgb = [0.0f32; 3];
            for c in 0..3 {
                let v = bg[c] * (1.0 - skin_w) + skin_rgb[c] * skin_w;
                let v = v + (highlight_rgb[c] - v) * glow_w + wave;
                rgb[c] = v.clamp(0.0, 1.0);
            }

            img.put_pixel(
                x,
                y,
                Rgba([
                    (rgb[0] * 255.0 + 0.5) as u8,
                    (rgb[1] * 255.0 + 0.5) as u8,
                    (rgb[2] * 255.0 + 0.5) as u8,
                    255,
                ]),
            );
        }
    }
    img
}

fn save_jpeg(img: &RgbaImage, path: &Path) -> Result<(), String> {
    let rgb = image::DynamicImage::ImageRgba8(img.clone()).to_rgb8();
    let mut buf = Vec::new();
    let mut enc = JpegEncoder::new_with_quality(&mut buf, 92);
    enc.encode_image(&rgb)
        .map_err(|e| format!("编码样片 JPEG 失败: {}", e))?;
    fs::write(path, buf).map_err(|e| format!("保存样片图片失败: {}", e))
}

impl SampleStore {
    pub fn load_or_init() -> Self {
        let root_dir = PathBuf::from("data").join("samples");
        let company_dir = PathBuf::from("data").join("company_samples");
        let meta_path = root_dir.join("samples.json");
        let _ = fs::create_dir_all(&root_dir);
        let _ = fs::create_dir_all(&company_dir);

        let mut store = Self {
            root_dir,
            company_dir,
            meta_path,
            items: Vec::new(),
        };

        if let Ok(raw) = fs::read_to_string(&store.meta_path) {
            if let Ok(items) = serde_json::from_str::<Vec<SampleItem>>(&raw) {
                if !items.is_empty() {
                    store.items = items;
                    return store;
                }
            }
        }

        store.seed_defaults();
        store
    }

    fn seed_defaults(&mut self) {
        let seeds: Vec<(&str, &str, &str, &str, &str, &str, bool, u64, [f32; 3], [f32; 3], [f32; 3], [f32; 3], [f32; 3])> = vec![
            (
                "sample_morandi_sunset",
                "2026 秋冬 · 暖阳莫兰迪",
                "new",
                "阶段新片 · 2026 Q4",
                "海边逆光 / 旅拍",
                "高光保留暖琥珀色温，阴影压低饱和呈莫兰迪灰粉，人物肤色明度建议维持 70% 左右。",
                true,
                128,
                [0.86, 0.72, 0.62],
                [0.64, 0.56, 0.54],
                [0.34, 0.31, 0.33],
                [0.88, 0.73, 0.64],
                [0.98, 0.87, 0.70],
            ),
            (
                "sample_french_film",
                "经典法式复古胶片",
                "regular",
                "常规主打品",
                "户外 / 旅拍",
                "Portra 400 胶片基调，暗部带微绿青，高光奶油暖调，适合阳光外景客片套系参考。",
                true,
                842,
                [0.84, 0.80, 0.70],
                [0.54, 0.56, 0.48],
                [0.21, 0.27, 0.25],
                [0.85, 0.71, 0.59],
                [0.96, 0.91, 0.79],
            ),
            (
                "sample_japanese_airy",
                "清透日系空气感",
                "regular",
                "常规主打品",
                "室内窗光 / 清新",
                "整体提亮阴影并降低对比度，高光清透微冷青，肤色白皙通透，适合室内窗光与日系外景。",
                false,
                615,
                [0.86, 0.91, 0.94],
                [0.72, 0.79, 0.82],
                [0.52, 0.58, 0.61],
                [0.92, 0.82, 0.77],
                [0.97, 0.99, 1.00],
            ),
            (
                "sample_studio_gray",
                "高级灰棚拍质感",
                "regular",
                "常规主打品",
                "棚拍 / 肖像",
                "中性冷灰背景基调，强立体感面部光比，控制肤色饱和度避免偏黄，适合主纱及棚拍精修。",
                false,
                530,
                [0.42, 0.44, 0.48],
                [0.31, 0.33, 0.36],
                [0.14, 0.15, 0.18],
                [0.82, 0.69, 0.62],
                [0.80, 0.83, 0.87],
            ),
        ];

        let ts = now_unix_secs();
        for (id, title, cat, stage, scene, note, pinned, usage, top, mid, bot, skin, hi) in seeds {
            let filename = format!("{}.jpg", id);
            let file_path = self.root_dir.join(&filename);
            let img = render_seed_sample(top, mid, bot, skin, hi);
            let sig = extract_color_signature(&img);
            let _ = save_jpeg(&img, &file_path);
            self.items.push(SampleItem {
                id: id.to_string(),
                title: title.to_string(),
                category: cat.to_string(),
                stage: stage.to_string(),
                scene: scene.to_string(),
                note: note.to_string(),
                pinned,
                usage_count: usage,
                filename,
                created_at: ts,
                signature: sig,
            });
        }
        let _ = self.save_meta();
    }

    fn save_meta(&self) -> Result<(), String> {
        let json = serde_json::to_string_pretty(&self.items)
            .map_err(|e| format!("序列化样片库失败: {}", e))?;
        fs::write(&self.meta_path, json).map_err(|e| format!("保存样片库元数据失败: {}", e))
    }

    pub fn list(&self, category: Option<&str>, scene: Option<&str>, q: Option<&str>) -> Vec<SampleItem> {
        let cat = category.unwrap_or("all").trim().to_ascii_lowercase();
        let sc = scene.unwrap_or("").trim().to_ascii_lowercase();
        let query = q.unwrap_or("").trim().to_ascii_lowercase();

        let mut list: Vec<SampleItem> = self
            .items
            .iter()
            .filter(|item| {
                let cat_ok = match cat.as_str() {
                    "" | "all" => item.category != "archive",
                    "fav" => item.pinned,
                    other => item.category == other,
                };
                if !cat_ok {
                    return false;
                }
                if !sc.is_empty() && sc != "全部" {
                    let s_l = item.scene.to_ascii_lowercase();
                    if !s_l.contains(&sc) && !item.title.to_ascii_lowercase().contains(&sc) {
                        return false;
                    }
                }
                if !query.is_empty() {
                    let hay = format!(
                        "{} {} {} {}",
                        item.title, item.stage, item.scene, item.note
                    )
                    .to_ascii_lowercase();
                    if !hay.contains(&query) {
                        return false;
                    }
                }
                true
            })
            .cloned()
            .collect();

        // Pinned first, then seasonal new, then usage_count desc
        list.sort_by(|a, b| {
            b.pinned
                .cmp(&a.pinned)
                .then_with(|| (b.category == "new").cmp(&(a.category == "new")))
                .then_with(|| b.usage_count.cmp(&a.usage_count))
        });
        list
    }

    pub fn counts(&self) -> serde_json::Value {
        let all = self.items.iter().filter(|i| i.category != "archive").count();
        let new_c = self.items.iter().filter(|i| i.category == "new").count();
        let regular = self.items.iter().filter(|i| i.category == "regular").count();
        let archive = self.items.iter().filter(|i| i.category == "archive").count();
        let fav = self.items.iter().filter(|i| i.pinned).count();
        let draft = self.items.iter().filter(|i| i.category == "draft").count();
        serde_json::json!({
            "all": all,
            "new": new_c,
            "regular": regular,
            "archive": archive,
            "fav": fav,
            "draft": draft,
            "total": self.items.len(),
        })
    }

    pub fn get(&self, id: &str) -> Option<&SampleItem> {
        self.items.iter().find(|i| i.id == id)
    }

    pub fn read_image_bytes(&self, id: &str) -> Result<Vec<u8>, String> {
        let item = self
            .get(id)
            .ok_or_else(|| format!("样片不存在: {}", id))?;
        let path = self.root_dir.join(&item.filename);
        fs::read(&path).map_err(|e| format!("读取样片文件失败: {}", e))
    }

    pub fn add_sample(
        &mut self,
        title: String,
        category: String,
        stage: String,
        scene: String,
        note: String,
        raw_image: &[u8],
    ) -> Result<SampleItem, String> {
        let img = image::load_from_memory(raw_image)
            .map_err(|e| format!("无法解码样片图像: {}", e))?
            .to_rgba8();
        let sig = extract_color_signature(&img);

        let id = format!("sample_{}", &Uuid::new_v4().simple().to_string()[..10]);
        let filename = format!("{}.jpg", id);
        let path = self.root_dir.join(&filename);

        // Save normalized high-res JPEG (max side 2048 so both display & color distill are crisp)
        let (w, h) = img.dimensions();
        let max_side = w.max(h);
        let to_save = if max_side > 2048 {
            let s = 2048.0 / (max_side as f64);
            resize(
                &img,
                ((w as f64) * s).round() as u32,
                ((h as f64) * s).round() as u32,
                FilterType::Lanczos3,
            )
        } else {
            img
        };
        save_jpeg(&to_save, &path)?;

        let item = SampleItem {
            id,
            title: if title.trim().is_empty() {
                "自定义参考样片".to_string()
            } else {
                title.trim().to_string()
            },
            category: match category.trim() {
                "new" | "regular" | "archive" | "draft" => category.trim().to_string(),
                _ => "new".to_string(),
            },
            stage: if stage.trim().is_empty() {
                "阶段新片".to_string()
            } else {
                stage.trim().to_string()
            },
            scene: if scene.trim().is_empty() {
                "棚拍 / 外景".to_string()
            } else {
                scene.trim().to_string()
            },
            note: if note.trim().is_empty() {
                "已自动提取色彩与光影特征，可用于 AI 双图参考生成。".to_string()
            } else {
                note.trim().to_string()
            },
            pinned: false,
            usage_count: 0,
            filename,
            created_at: now_unix_secs(),
            signature: sig,
        };
        self.items.insert(0, item.clone());
        self.save_meta()?;
        Ok(item)
    }

    pub fn update_sample(
        &mut self,
        id: &str,
        title: Option<String>,
        category: Option<String>,
        stage: Option<String>,
        scene: Option<String>,
        note: Option<String>,
        pinned: Option<bool>,
        inc_usage: bool,
    ) -> Result<SampleItem, String> {
        let idx = self
            .items
            .iter()
            .position(|i| i.id == id)
            .ok_or_else(|| format!("样片不存在: {}", id))?;
        let item = &mut self.items[idx];
        if let Some(t) = title {
            if !t.trim().is_empty() {
                item.title = t.trim().to_string();
            }
        }
        if let Some(c) = category {
            if matches!(c.as_str(), "new" | "regular" | "archive" | "draft") {
                item.category = c.clone();
                if c == "regular" && stage.is_none() {
                    item.stage = "常规主打品".to_string();
                } else if c == "archive" && stage.is_none() {
                    item.stage = "往期归档".to_string();
                }
            }
        }
        if let Some(st) = stage {
            item.stage = st;
        }
        if let Some(sc) = scene {
            item.scene = sc;
        }
        if let Some(n) = note {
            item.note = n;
        }
        if let Some(p) = pinned {
            item.pinned = p;
        }
        if inc_usage {
            item.usage_count = item.usage_count.saturating_add(1);
        }
        let cloned = item.clone();
        self.save_meta()?;
        Ok(cloned)
    }

    pub fn delete_sample(&mut self, id: &str) -> Result<(), String> {
        let idx = self
            .items
            .iter()
            .position(|i| i.id == id)
            .ok_or_else(|| format!("样片不存在: {}", id))?;
        let removed = self.items.remove(idx);
        let _ = fs::remove_file(self.root_dir.join(&removed.filename));
        self.save_meta()?;
        Ok(())
    }

    /// Scan `data/company_samples/` for newly dropped studio reference images and import them.
    pub fn sync_company_catalog(&mut self) -> Result<(usize, usize), String> {
        let _ = fs::create_dir_all(&self.company_dir);
        let mut synced = 0usize;
        if let Ok(entries) = fs::read_dir(&self.company_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }
                let ext = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if !matches!(ext.as_str(), "jpg" | "jpeg" | "png" | "webp") {
                    continue;
                }
                let stem = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("公司新片")
                    .to_string();
                if self.items.iter().any(|i| i.title == stem) {
                    continue;
                }
                if let Ok(raw) = fs::read(&path) {
                    if self
                        .add_sample(
                            stem,
                            "new".to_string(),
                            "公司同步新片".to_string(),
                            "公司标准样片".to_string(),
                            "从公司样片同步目录自动导入".to_string(),
                            &raw,
                        )
                        .is_ok()
                    {
                        synced += 1;
                    }
                }
            }
        }
        Ok((synced, self.items.len()))
    }

    pub fn predict(
        &self,
        photo: &RgbaImage,
        seasonal_new_boost: bool,
        min_threshold: u32,
    ) -> (String, Vec<SamplePrediction>) {
        let photo_sig = extract_color_signature(photo);
        let reason = describe_photo_lighting(&photo_sig);

        let mut ranked: Vec<SamplePrediction> = self
            .items
            .iter()
            .filter(|i| i.category != "archive")
            .map(|item| {
                let mut score = similarity_score(&photo_sig, &item.signature);
                if seasonal_new_boost && item.category == "new" {
                    score = (score + 10.0).min(99.0);
                }
                if item.pinned {
                    score = (score + 2.0).min(99.0);
                }
                let score_u32 = score.round() as u32;
                SamplePrediction {
                    id: item.id.clone(),
                    title: item.title.clone(),
                    category: item.category.clone(),
                    stage: item.stage.clone(),
                    scene: item.scene.clone(),
                    pinned: item.pinned,
                    score: score_u32,
                    above_threshold: score_u32 >= min_threshold,
                    image_url: format!("/api/samples/{}/image", item.id),
                }
            })
            .collect();

        ranked.sort_by(|a, b| b.score.cmp(&a.score));
        ranked.truncate(3);
        (reason, ranked)
    }
}
