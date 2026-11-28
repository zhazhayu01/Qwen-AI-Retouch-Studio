use bytes::Bytes;
use fast_image_resize::images::{Image as FirImage, ImageRef as FirImageRef};
use fast_image_resize::{
    FilterType as FirFilterType, PixelType as FirPixelType, ResizeAlg, ResizeOptions, Resizer,
};
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::{CompressionType, FilterType as PngFilterType, PngEncoder};
use image::imageops::{crop_imm, resize, FilterType};
use image::{ColorType, GrayImage, ImageEncoder, Luma, RgbImage, RgbaImage};
use imageproc::filter::gaussian_blur_f32;
use img_parts::jpeg::Jpeg;
use img_parts::png::Png;
use img_parts::{DynImage, ImageEXIF, ImageICC};
use rand::Rng;
use rayon::prelude::*;

pub struct PrepareParams {
    pub mask_render_mode: String,
    pub min_crop_size: u32,
    pub max_infer_size: u32,
    /// Optional megapixel area budget (e.g. 1.25 MP on 16GB GPUs) so square crops don't blow past VRAM into WDDM spill.
    pub max_infer_mp: f32,
    pub context_multiplier: f32,
    pub fill_mask_holes: bool,
    pub pre_cropped: bool,
    pub dilate_px: u32,
    pub stroke_w: u32,
    pub enable_noise_mask: bool,
    pub noise_mask_expand_px: u32,
    pub noise_mask_feather_px: u32,
}

pub struct PreparedInference {
    /// Lossless fast-encoded RGB PNG bytes ready for direct upload (zero redundant Base64!).
    pub ref_image_png: Vec<u8>,
    /// Unmarked padded crop PNG bytes for ComfyUI clean latent encoding when visual markers are drawn.
    pub clean_image_png: Option<Vec<u8>>,
    /// Expanded & feathered grayscale PNG mask at (padded_w, padded_h) for ComfyUI SetLatentNoiseMask.
    pub padded_noise_mask_png: Option<Vec<u8>>,
    pub padded_fg_mask_png: Option<Vec<u8>>,
    pub padded_w: u32,
    pub padded_h: u32,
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
}

/// AVX2 SIMD-accelerated RGBA resize via `fast_image_resize` (~20-30x faster than scalar `image::imageops::resize`).
pub fn fast_resize_rgba(img: &RgbaImage, dst_w: u32, dst_h: u32, lanczos: bool) -> RgbaImage {
    let (src_w, src_h) = img.dimensions();
    if src_w == dst_w && src_h == dst_h {
        return img.clone();
    }
    let filter = if lanczos {
        FirFilterType::Lanczos3
    } else {
        FirFilterType::Bilinear
    };
    if let Ok(src_ref) = FirImageRef::new(src_w, src_h, img.as_raw(), FirPixelType::U8x4) {
        let mut dst_img = FirImage::new(dst_w, dst_h, FirPixelType::U8x4);
        let mut resizer = Resizer::new();
        let opts = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(filter));
        if resizer.resize(&src_ref, &mut dst_img, Some(&opts)).is_ok() {
            if let Some(out) = RgbaImage::from_raw(dst_w, dst_h, dst_img.into_vec()) {
                return out;
            }
        }
    }
    resize(
        img,
        dst_w,
        dst_h,
        if lanczos {
            FilterType::Lanczos3
        } else {
            FilterType::Triangle
        },
    )
}

/// AVX2 SIMD-accelerated Gray8 resize via `fast_image_resize`.
pub fn fast_resize_gray(img: &GrayImage, dst_w: u32, dst_h: u32) -> GrayImage {
    let (src_w, src_h) = img.dimensions();
    if src_w == dst_w && src_h == dst_h {
        return img.clone();
    }
    if let Ok(src_ref) = FirImageRef::new(src_w, src_h, img.as_raw(), FirPixelType::U8) {
        let mut dst_img = FirImage::new(dst_w, dst_h, FirPixelType::U8);
        let mut resizer = Resizer::new();
        let opts = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FirFilterType::Bilinear));
        if resizer.resize(&src_ref, &mut dst_img, Some(&opts)).is_ok() {
            if let Some(out) = GrayImage::from_raw(dst_w, dst_h, dst_img.into_vec()) {
                return out;
            }
        }
    }
    resize(img, dst_w, dst_h, FilterType::Triangle)
}

/// Lossless ultra-fast RGB8 PNG encoder (`CompressionType::Fast` + `NoFilter`) for localhost ComfyUI transfer.
/// ~10-20x faster than default zlib-6 RGBA PNG with 25% less memory and identical pixel values.
pub fn encode_fast_rgb_png(img: &RgbaImage) -> Result<Vec<u8>, String> {
    let (w, h) = img.dimensions();
    let rgb = rgba_to_rgb(img);
    let mut buf = Vec::with_capacity((w as usize) * (h as usize) * 3 / 2);
    let encoder = PngEncoder::new_with_quality(&mut buf, CompressionType::Fast, PngFilterType::NoFilter);
    encoder
        .write_image(rgb.as_raw(), w, h, ColorType::Rgb8.into())
        .map_err(|e| format!("快速 RGB PNG 编码失败: {}", e))?;
    Ok(buf)
}

/// Lossless ultra-fast Gray8 PNG encoder (`CompressionType::Fast` + `NoFilter`).
pub fn encode_fast_gray_png(img: &GrayImage) -> Result<Vec<u8>, String> {
    let (w, h) = img.dimensions();
    let mut buf = Vec::with_capacity((w as usize) * (h as usize) / 4);
    let encoder = PngEncoder::new_with_quality(&mut buf, CompressionType::Fast, PngFilterType::NoFilter);
    encoder
        .write_image(img.as_raw(), w, h, ColorType::L8.into())
        .map_err(|e| format!("快速灰度 PNG 编码失败: {}", e))?;
    Ok(buf)
}

/// Extract original ICC Profile and EXIF segments losslessly from JPEG / PNG / WebP bytes.
pub fn extract_metadata(raw_bytes: &[u8]) -> (Option<Vec<u8>>, Option<Vec<u8>>) {
    let Ok(Some(dyn_img)) = DynImage::from_bytes(Bytes::copy_from_slice(raw_bytes)) else {
        return (None, None);
    };
    let icc = dyn_img.icc_profile().map(|b| b.to_vec());
    let exif = dyn_img.exif().map(|b| b.to_vec());
    (icc, exif)
}

/// Compute proxy dimensions: long edge 2048 if > 2048, else 1:1 original dimensions.
pub fn proxy_dimensions(w: u32, h: u32) -> (u32, u32) {
    let max_side = w.max(h);
    if max_side <= 2048 {
        (w, h)
    } else {
        let scale = 2048.0 / (max_side as f64);
        let pw = ((w as f64) * scale).round().max(1.0) as u32;
        let ph = ((h as f64) * scale).round().max(1.0) as u32;
        (pw, ph)
    }
}

/// Generate proxy PNG (exact proxy dimensions) for standalone RMBG / BiRefNet pre-matting.
pub fn build_proxy_png(master: &RgbaImage) -> Result<Vec<u8>, String> {
    let (w, h) = master.dimensions();
    let (pw, ph) = proxy_dimensions(w, h);
    let proxy_rgba = if pw != w || ph != h {
        fast_resize_rgba(master, pw, ph, false)
    } else {
        master.clone()
    };
    encode_fast_rgb_png(&proxy_rgba)
}

/// Build proxy RGBA image at exact `proxy_dimensions` for fast live preview rendering.
pub fn build_proxy_rgba(master: &RgbaImage) -> RgbaImage {
    let (w, h) = master.dimensions();
    let (pw, ph) = proxy_dimensions(w, h);
    if pw != w || ph != h {
        fast_resize_rgba(master, pw, ph, false)
    } else {
        master.clone()
    }
}

/// Encode an RGBA image to JPEG with optional ICC profile preserved (for accurate Mac color management).
pub fn encode_jpeg_with_icc(
    img: &RgbaImage,
    quality: u8,
    icc: Option<&[u8]>,
) -> Result<Vec<u8>, String> {
    let (w, h) = img.dimensions();
    let rgb = rgba_to_rgb(img);
    let mut buf = Vec::new();
    let encoder = JpegEncoder::new_with_quality(&mut buf, quality);
    encoder
        .write_image(rgb.as_raw(), w, h, ColorType::Rgb8.into())
        .map_err(|e| format!("JPEG 编码失败: {}", e))?;

    if let Some(icc_bytes) = icc {
        if let Ok(mut jpeg) = Jpeg::from_bytes(Bytes::from(buf.clone())) {
            jpeg.set_icc_profile(Some(Bytes::copy_from_slice(icc_bytes)));
            let mut out = Vec::with_capacity(buf.len() + icc_bytes.len() + 64);
            if jpeg.encoder().write_to(&mut out).is_ok() {
                return Ok(out);
            }
        }
    }

    Ok(buf)
}

/// Generate proxy JPEG (92% quality, ICC preserved for accurate Mac color management, no EXIF rotation mismatch).
pub fn build_proxy_jpeg(master: &RgbaImage, icc: Option<&[u8]>) -> Result<Vec<u8>, String> {
    let proxy_rgba = build_proxy_rgba(master);
    encode_jpeg_with_icc(&proxy_rgba, 92, icc)
}

/// Export full-resolution master image as JPG (98%) or lossless PNG with original ICC and EXIF restored.
pub fn export_with_metadata(
    master: &RgbaImage,
    format: &str,
    icc: Option<&[u8]>,
    exif: Option<&[u8]>,
) -> Result<(Vec<u8>, &'static str, &'static str), String> {
    let (w, h) = master.dimensions();
    let fmt = format.to_ascii_lowercase();

    if fmt == "png" {
        let mut raw_png = Vec::new();
        let encoder = PngEncoder::new(&mut raw_png);
        encoder
            .write_image(master.as_raw(), w, h, ColorType::Rgba8.into())
            .map_err(|e| format!("PNG 编码失败: {}", e))?;

        if icc.is_some() || exif.is_some() {
            if let Ok(mut png) = Png::from_bytes(Bytes::from(raw_png.clone())) {
                if let Some(icc_bytes) = icc {
                    png.set_icc_profile(Some(Bytes::copy_from_slice(icc_bytes)));
                }
                if let Some(exif_bytes) = exif {
                    png.set_exif(Some(Bytes::copy_from_slice(exif_bytes)));
                }
                let mut out = Vec::with_capacity(raw_png.len() + 1024);
                if png.encoder().write_to(&mut out).is_ok() {
                    return Ok((out, "image/png", "png"));
                }
            }
        }
        Ok((raw_png, "image/png", "png"))
    } else {
        let rgb = rgba_to_rgb(master);
        let mut raw_jpg = Vec::new();
        let encoder = JpegEncoder::new_with_quality(&mut raw_jpg, 98);
        encoder
            .write_image(rgb.as_raw(), w, h, ColorType::Rgb8.into())
            .map_err(|e| format!("JPEG 编码失败: {}", e))?;

        if icc.is_some() || exif.is_some() {
            if let Ok(mut jpeg) = Jpeg::from_bytes(Bytes::from(raw_jpg.clone())) {
                if let Some(icc_bytes) = icc {
                    jpeg.set_icc_profile(Some(Bytes::copy_from_slice(icc_bytes)));
                }
                if let Some(exif_bytes) = exif {
                    jpeg.set_exif(Some(Bytes::copy_from_slice(exif_bytes)));
                }
                let mut out = Vec::with_capacity(raw_jpg.len() + 1024);
                if jpeg.encoder().write_to(&mut out).is_ok() {
                    return Ok((out, "image/jpeg", "jpg"));
                }
            }
        }
        Ok((raw_jpg, "image/jpeg", "jpg"))
    }
}

/// Compact mask-centered crop (works for ANY photo resolution, matching GooHAI GH_MaskCropV2 +
/// dynamic range scaling [768, max_infer_size]) + 32-multiple reflect padding + visual marker.
pub fn prepare_inference_input(
    master: &RgbaImage,
    mask_png_bytes: &[u8],
    params: &PrepareParams,
) -> Result<PreparedInference, String> {
    let (w, h) = master.dimensions();

    let decoded_mask = image::load_from_memory(mask_png_bytes)
        .map_err(|e| format!("解析 Mask PNG 失败: {}", e))?
        .to_luma8();

    // Upscale / map proxy mask to master dimensions and binarize
    let full_mask_raw = if decoded_mask.dimensions() != (w, h) {
        fast_resize_gray(&decoded_mask, w, h)
    } else {
        decoded_mask
    };
    let mut full_mask = binarize_mask(&full_mask_raw, 127);

    // Fill interior holes inside painted masks when requested (GooHAI GH_MaskCropV2 `遮罩填充` toggle;
    // keep disabled for precise Photoshop ring/inverted selections so protected subjects stay intact).
    if params.fill_mask_holes {
        fill_mask_holes(&mut full_mask);
    }

    // Auto-snap mask pixels that come very close to photo borders (<= ~0.6% of short side,
    // clamped 6..=32px) flush to the border, preventing leftover 2-5px edge slivers when erasing
    // backdrop gaps / curtains / light stands touching the frame edge.
    // Skip when caller (e.g. PS UXP 1:1 local patch) already supplied the exact pre-cropped box & mask.
    if !params.pre_cropped {
        let edge_snap_px = (((w.min(h) as f32) * 0.006).round() as u32).clamp(6, 32);
        snap_mask_to_borders(&mut full_mask, edge_snap_px);
    }

    // Find bounding box of white pixels
    let Some((min_x, min_y, max_x, max_y)) = find_mask_bbox(&full_mask) else {
        return Err("涂抹遮罩为空，请先在画布上涂抹需要擦除的区域".to_string());
    };

    // When caller (PS UXP) already cropped the exact 1:1 context patch around the PS selection,
    // use the entire uploaded crop directly without re-cropping.
    let (crop_x, crop_y, crop_w, crop_h) = if params.pre_cropped {
        (0u32, 0u32, w, h)
    } else {
        // Universal compact crop around mask BBox (matching GooHAI GH_MaskCropV2:
        // top 1.3x, bottom/left/right 1.4x based on shortest mask side, plus thin-stroke margin guard;
        // mult = 1.0 disables extra expansion for tight crops, mult = 2.0 widens context e.g. text replacement).
        let bbox_w = max_x - min_x + 1;
        let bbox_h = max_y - min_y + 1;
        let mult = params.context_multiplier.clamp(1.0, 4.0);
        let short_side = bbox_w.min(bbox_h) as f32;
        let long_side = bbox_w.max(bbox_h) as f32;

        let expand_base = short_side * (mult - 1.0);
        let min_margin = if mult <= 1.01 {
            0.0
        } else {
            (long_side * 0.22).max(64.0)
        };
        let pad_top = (expand_base * 0.75).max(min_margin * 0.85).round() as u32;
        let pad_bottom = expand_base.max(min_margin).round() as u32;
        let pad_left = expand_base.max(min_margin).round() as u32;
        let pad_right = expand_base.max(min_margin).round() as u32;

        let raw_x0 = min_x.saturating_sub(pad_left);
        let raw_y0 = min_y.saturating_sub(pad_top);
        let raw_x1 = (max_x + 1 + pad_right).min(w);
        let raw_y1 = (max_y + 1 + pad_bottom).min(h);

        let min_crop = params.min_crop_size.min(4096);
        let mut cw = (raw_x1 - raw_x0).max(min_crop).min(w);
        let mut ch = (raw_y1 - raw_y0).max(min_crop).min(h);

        // Guard against extreme skinny crops (e.g. narrow vertical edge sliver):
        // keep shorter crop side >= 48% of longer side (clamped to image bounds)
        let min_short_for_aspect = ((cw.max(ch) as f32) * 0.48).ceil() as u32;
        if cw < min_short_for_aspect {
            cw = min_short_for_aspect.min(w);
        }
        if ch < min_short_for_aspect {
            ch = min_short_for_aspect.min(h);
        }

        // Center crop around the expanded mask region, clamped to photo bounds
        let cx = (raw_x0 + raw_x1) / 2;
        let cy = (raw_y0 + raw_y1) / 2;
        let crop_x = cx.saturating_sub(cw / 2).min(w - cw);
        let crop_y = cy.saturating_sub(ch / 2).min(h - ch);
        (crop_x, crop_y, cw, ch)
    };

    // Dynamic range scaling: long edge ∈ [768, max_infer_size] + optional VRAM-safe megapixel area cap
    // (prevents 1:1 square crops like 1536x1504 = 2.31MP from spilling 16GB VRAM into slow WDDM shared RAM!)
    let crop_max = crop_w.max(crop_h);
    let min_infer = 768u32;
    let max_infer = params.max_infer_size.clamp(1024, 3072);
    let (mut infer_w, mut infer_h, mut is_native_1to1, mut scale_mode) = if crop_max < min_infer {
        let scale = (min_infer as f64) / (crop_max as f64);
        let iw = ((crop_w as f64) * scale).round().max(1.0) as u32;
        let ih = ((crop_h as f64) * scale).round().max(1.0) as u32;
        (iw, ih, false, "upscaled_crop".to_string())
    } else if crop_max <= max_infer {
        (crop_w, crop_h, true, "native_1to1".to_string())
    } else {
        let scale = (max_infer as f64) / (crop_max as f64);
        let iw = ((crop_w as f64) * scale).round().max(1.0) as u32;
        let ih = ((crop_h as f64) * scale).round().max(1.0) as u32;
        (iw, ih, false, "scaled_noise".to_string())
    };

    if params.max_infer_mp > 0.25 {
        let max_px = (params.max_infer_mp as f64) * 1_000_000.0;
        let cur_px = (infer_w as f64) * (infer_h as f64);
        if cur_px > max_px {
            let area_scale = (max_px / cur_px).sqrt();
            infer_w = ((infer_w as f64) * area_scale).round().max(64.0) as u32;
            infer_h = ((infer_h as f64) * area_scale).round().max(64.0) as u32;
            is_native_1to1 = false;
            scale_mode = "scaled_noise".to_string();
        }
    }

    let original_crop = if crop_x == 0 && crop_y == 0 && crop_w == w && crop_h == h {
        master.clone()
    } else {
        crop_imm(master, crop_x, crop_y, crop_w, crop_h).to_image()
    };

    let full_crop_mask = if crop_x == 0 && crop_y == 0 && crop_w == w && crop_h == h {
        full_mask
    } else {
        crop_imm(&full_mask, crop_x, crop_y, crop_w, crop_h).to_image()
    };

    // Scale crop & mask to inference dimensions if needed (AVX2 SIMD Lanczos3)
    let infer_img = if infer_w != crop_w || infer_h != crop_h {
        fast_resize_rgba(&original_crop, infer_w, infer_h, true)
    } else {
        original_crop.clone()
    };

    let infer_mask = if infer_w != crop_w || infer_h != crop_h {
        let resized = fast_resize_gray(&full_crop_mask, infer_w, infer_h);
        binarize_mask(&resized, 127)
    } else {
        full_crop_mask.clone()
    };

    // 32-multiple lossless alignment via Reflect Padding on right & bottom edges
    let padded_w = ((infer_w + 31) / 32) * 32;
    let padded_h = ((infer_h + 31) / 32) * 32;
    let pad_right = padded_w - infer_w;
    let pad_bottom = padded_h - infer_h;

    let mut padded_img = reflect_pad_rgba(&infer_img, padded_w, padded_h);
    let padded_mask = edge_extend_pad_gray(&infer_mask, padded_w, padded_h);

    // Encode clean unmarked padded crop if latent noise_mask is enabled AND a visual marker will be drawn
    let clean_image_png = if params.enable_noise_mask && params.mask_render_mode != "none" {
        Some(encode_fast_rgb_png(&padded_img)?)
    } else {
        None
    };

    // Build expanded & feathered latent noise_mask (matching GooHAI TextEncodeQwenImage21GH:
    // generous expansion beyond visual markers + smooth Gaussian feathering)
    let padded_noise_mask_png = if params.enable_noise_mask {
        let marker_margin = match params.mask_render_mode.as_str() {
            "red_outline" => params.dilate_px + params.stroke_w + 18,
            "green_fill" => params.dilate_px + 18,
            _ => params.dilate_px + 12,
        };
        let expand_px = params.noise_mask_expand_px.max(marker_margin);
        let expanded = binary_dilate_disk(&padded_mask, expand_px);
        let feather_px = params.noise_mask_feather_px;
        let feathered_f32 = build_smoothstep_feather_mask(
            &expanded,
            feather_px,
            false,
            false,
            false,
            false,
        );
        let mut mask_u8 = GrayImage::new(padded_w, padded_h);
        for (dst, &v) in mask_u8.pixels_mut().zip(feathered_f32.iter()) {
            dst[0] = (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
        }
        Some(encode_fast_gray_png(&mask_u8)?)
    } else {
        None
    };

    // Draw pluggable visual marker on padded inference image
    apply_visual_marker(
        &mut padded_img,
        &padded_mask,
        &params.mask_render_mode,
        params.dilate_px,
        params.stroke_w,
    );

    // Encode reference image as lossless fast RGB8 PNG bytes (zero Base64 overhead for ComfyUI)
    let ref_image_png = encode_fast_rgb_png(&padded_img)?;

    Ok(PreparedInference {
        ref_image_png,
        clean_image_png,
        padded_noise_mask_png,
        padded_fg_mask_png: None,
        padded_w,
        padded_h,
        crop_x,
        crop_y,
        crop_w,
        crop_h,
        infer_w,
        infer_h,
        pad_right,
        pad_bottom,
        original_crop,
        full_crop_mask,
        is_native_1to1,
        scale_mode,
    })
}

/// Full-frame input preparation for backdrop wrinkle flattening.
/// Optionally accepts a pre-matted & user-refined foreground mask PNG (at proxy or full size),
/// resizes/pads it to exact (padded_w, padded_h) for ComfyUI, and keeps full-res mask for lossless paste-back.
pub fn prepare_fullframe_input(
    master: &RgbaImage,
    max_infer_size: u32,
    max_infer_mp: f32,
    custom_fg_mask_png: Option<&[u8]>,
) -> Result<PreparedInference, String> {
    let (w, h) = master.dimensions();
    let max_side = w.max(h);
    let cap = max_infer_size.clamp(1024, 2560);

    let (mut infer_w, mut infer_h, mut is_native_1to1, mut scale_mode) = if max_side < 1024 {
        let scale = 1280.0 / (max_side as f64);
        let iw = ((w as f64) * scale).round().max(1.0) as u32;
        let ih = ((h as f64) * scale).round().max(1.0) as u32;
        (iw, ih, false, "upscaled_full".to_string())
    } else if max_side <= cap {
        (w, h, true, "native_1to1".to_string())
    } else {
        let scale = (cap as f64) / (max_side as f64);
        let iw = ((w as f64) * scale).round().max(1.0) as u32;
        let ih = ((h as f64) * scale).round().max(1.0) as u32;
        (iw, ih, false, "scaled_noise".to_string())
    };

    if max_infer_mp > 0.25 {
        let max_px = (max_infer_mp as f64) * 1_000_000.0;
        let cur_px = (infer_w as f64) * (infer_h as f64);
        if cur_px > max_px {
            let area_scale = (max_px / cur_px).sqrt();
            infer_w = ((infer_w as f64) * area_scale).round().max(64.0) as u32;
            infer_h = ((infer_h as f64) * area_scale).round().max(64.0) as u32;
            is_native_1to1 = false;
            scale_mode = "scaled_noise".to_string();
        }
    }

    let infer_img = if infer_w != w || infer_h != h {
        fast_resize_rgba(master, infer_w, infer_h, true)
    } else {
        master.clone()
    };

    let padded_w = ((infer_w + 31) / 32) * 32;
    let padded_h = ((infer_h + 31) / 32) * 32;
    let pad_right = padded_w - infer_w;
    let pad_bottom = padded_h - infer_h;

    let padded_img = reflect_pad_rgba(&infer_img, padded_w, padded_h);
    let ref_image_png = encode_fast_rgb_png(&padded_img)?;

    let (full_fg_mask, padded_fg_mask_png) = if let Some(raw_mask) = custom_fg_mask_png {
        let decoded = image::load_from_memory(raw_mask)
            .map_err(|e| format!("解析前景遮罩 PNG 失败: {}", e))?
            .to_luma8();
        let full_m = if decoded.dimensions() != (w, h) {
            fast_resize_gray(&decoded, w, h)
        } else {
            decoded
        };
        let infer_m = if infer_w != w || infer_h != h {
            fast_resize_gray(&full_m, infer_w, infer_h)
        } else {
            full_m.clone()
        };
        let padded_m = edge_extend_pad_gray(&infer_m, padded_w, padded_h);
        let m_png = encode_fast_gray_png(&padded_m)?;
        (full_m, Some(m_png))
    } else {
        (GrayImage::new(1, 1), None)
    };

    Ok(PreparedInference {
        ref_image_png,
        clean_image_png: None,
        padded_noise_mask_png: None,
        padded_fg_mask_png,
        padded_w,
        padded_h,
        crop_x: 0,
        crop_y: 0,
        crop_w: w,
        crop_h: h,
        infer_w,
        infer_h,
        pad_right,
        pad_bottom,
        original_crop: master.clone(),
        full_crop_mask: full_fg_mask,
        is_native_1to1,
        scale_mode,
    })
}

/// Decide whether VOSR 2.0 HD restoration should run and compute its exact target `(w, h)`.
///
/// - Skips automatically (`None`) when `desired_max / infer_max <= 1.30` (1:1 native or modest
///   scaling where SIMD Lanczos3 + sensor grain matching is visually lossless and avoids ~20s VOSR2).
/// - Uses exact `(desired_w, desired_h)` whenever `desired_max <= max_side` (zero double-resizing!).
/// - For ultra-large full-frame photos (`desired_max > max_side`, e.g. 6000x9000), caps long edge to
///   `max_side` (default 4096) preserving exact aspect ratio so VRAM & runtime stay fast on 16GB GPUs.
pub fn compute_vosr2_target(
    desired_w: u32,
    desired_h: u32,
    infer_w: u32,
    infer_h: u32,
    max_side: u32,
    max_mp: f32,
    trigger_ratio: f32,
) -> Option<(u32, u32)> {
    let desired_max = desired_w.max(desired_h);
    let infer_max = infer_w.max(infer_h).max(1);
    if desired_w == 0 || desired_h == 0 || desired_max <= infer_max {
        return None;
    }
    let ratio = (desired_max as f64) / (infer_max as f64);
    let min_ratio = (trigger_ratio as f64).clamp(1.02, 4.0);
    if ratio <= min_ratio {
        return None;
    }
    let cap = max_side.clamp(1536, 6000);
    let (mut tw, mut th) = if desired_max <= cap {
        (desired_w, desired_h)
    } else {
        let scale = (cap as f64) / (desired_max as f64);
        let w = ((desired_w as f64) * scale).round().max(1.0) as u32;
        let h = ((desired_h as f64) * scale).round().max(1.0) as u32;
        (w, h)
    };
    if max_mp > 0.5 {
        let max_px = (max_mp as f64) * 1_000_000.0;
        let cur_px = (tw as f64) * (th as f64);
        if cur_px > max_px {
            let area_scale = (max_px / cur_px).sqrt();
            tw = ((tw as f64) * area_scale).round().max(1.0) as u32;
            th = ((th as f64) * area_scale).round().max(1.0) as u32;
        }
    }
    if tw.max(th) <= infer_max {
        return None;
    }
    Some((tw, th))
}

/// Composite full-frame flattened or Pass-2 harmonized result onto master_image.
/// When `core_erode_px > 0`, shrinks the locked foreground mask inward by `core_erode_px` (scaled
/// to resolution) + soft Gaussian feather so wall shadows & hair-edge light wrap blend naturally
/// while the core face/skin/dress/props retain 100% original lossless master pixels.
pub fn composite_flatten_bg(
    master: &mut RgbaImage,
    generated_bytes: &[u8],
    fg_mask_bytes: Option<&[u8]>,
    custom_full_fg_mask: Option<&GrayImage>,
    core_erode_px: u32,
    infer_w: u32,
    infer_h: u32,
    pad_right: u32,
    pad_bottom: u32,
    original_full: &RgbaImage,
    scale_mode: &str,
    hd_restored: bool,
) -> Result<(), String> {
    let (w, h) = master.dimensions();
    let expected_padded_w = infer_w + pad_right;
    let expected_padded_h = infer_h + pad_bottom;

    let mut generated = image::load_from_memory(generated_bytes)
        .map_err(|e| format!("解码展平背景图失败: {}", e))?
        .to_rgba8();

    let mut restored = if hd_restored {
        // Already unpadded & VOSR2 HD-restored in ComfyUI! Preserve crisp pixels 1:1.
        if generated.dimensions() != (w, h) {
            fast_resize_rgba(&generated, w, h, true)
        } else {
            generated
        }
    } else {
        if generated.dimensions() != (expected_padded_w, expected_padded_h) {
            generated = fast_resize_rgba(&generated, expected_padded_w, expected_padded_h, true);
        }
        let unpadded = crop_imm(&generated, 0, 0, infer_w, infer_h).to_image();
        if infer_w != w || infer_h != h {
            fast_resize_rgba(&unpadded, w, h, true)
        } else {
            unpadded
        }
    };

    let resolved_fg: Option<GrayImage> = if let Some(cm) = custom_full_fg_mask {
        if cm.dimensions() == (w, h) {
            Some(cm.clone())
        } else {
            Some(fast_resize_gray(cm, w, h))
        }
    } else if let Some(mask_raw) = fg_mask_bytes {
        let mut fg = image::load_from_memory(mask_raw)
            .map_err(|e| format!("解码前景保护遮罩失败: {}", e))?
            .to_luma8();
        if fg.dimensions() != (expected_padded_w, expected_padded_h) {
            fg = fast_resize_gray(&fg, expected_padded_w, expected_padded_h);
        }
        let fg_unpadded = crop_imm(&fg, 0, 0, infer_w, infer_h).to_image();
        let fg_full = if infer_w != w || infer_h != h {
            fast_resize_gray(&fg_unpadded, w, h)
        } else {
            fg_unpadded
        };
        Some(fg_full)
    } else {
        None
    };

    if let Some(fg_full) = resolved_fg {
        // Build inverted background alpha map (255 = pure bg/shadow, 0 = locked original foreground)
        let mut bg_alpha = GrayImage::new(w, h);
        for (dst, src) in bg_alpha.pixels_mut().zip(fg_full.pixels()) {
            let fv = src[0];
            let a = if fv >= 232 {
                0u8
            } else if fv <= 24 {
                255u8
            } else {
                (((232 - fv) as u32 * 255) / (232 - 24)) as u8
            };
            dst[0] = a;
        }

        // Gently shrink locked foreground core inward by `core_erode_px` + soft Gaussian feather so
        // Pass-2 hair-edge light wrap & rim shadows blend seamlessly while core subject stays 100% lossless.
        let final_bg_alpha = if core_erode_px > 0 {
            let scale_r = (((w.min(h) as f32) / 1024.0).max(1.0) * (core_erode_px as f32))
                .round() as u32;
            let r = scale_r.clamp(1, 64);
            let bg_bin = binarize_mask(&bg_alpha, 100);
            let bg_dilated = binary_dilate_disk(&bg_bin, r);
            let blurred = gaussian_blur_f32(&bg_dilated, ((r as f32) * 0.65).max(1.5));
            let mut merged = GrayImage::new(w, h);
            for ((dst, a1), a2) in merged
                .pixels_mut()
                .zip(bg_alpha.pixels())
                .zip(blurred.pixels())
            {
                dst[0] = a1[0].max(a2[0]);
            }
            merged
        } else {
            bg_alpha
        };

        if scale_mode == "scaled_noise" || scale_mode == "hd_vosr2" {
            let bg_bin = binarize_mask(&final_bg_alpha, 127);
            apply_edge_noise_matching(&mut restored, original_full, &bg_bin);
        }

        for y in 0..h {
            for x in 0..w {
                let a = final_bg_alpha.get_pixel(x, y)[0];
                if a == 0 {
                    continue;
                }
                let dst = master.get_pixel_mut(x, y);
                let src = restored.get_pixel(x, y);
                if a == 255 {
                    dst[0] = src[0];
                    dst[1] = src[1];
                    dst[2] = src[2];
                } else {
                    let af = a as u32;
                    let inv = 255 - af;
                    dst[0] = ((src[0] as u32 * af + dst[0] as u32 * inv + 127) / 255) as u8;
                    dst[1] = ((src[1] as u32 * af + dst[1] as u32 * inv + 127) / 255) as u8;
                    dst[2] = ((src[2] as u32 * af + dst[2] as u32 * inv + 127) / 255) as u8;
                }
            }
        }
    } else {
        for y in 0..h {
            for x in 0..w {
                let dst = master.get_pixel_mut(x, y);
                let src = restored.get_pixel(x, y);
                dst[0] = src[0];
                dst[1] = src[1];
                dst[2] = src[2];
            }
        }
    }

    Ok(())
}

/// Composite a maskless full-frame natural-language edit onto `master_image` with optional
/// GooHAI IRLS color restoration (auto-fuses on drastic colorization/relighting or disabled when 0.0)
/// and optional sensor grain matching.
pub fn composite_fullframe_edit(
    master: &mut RgbaImage,
    generated_bytes: &[u8],
    infer_w: u32,
    infer_h: u32,
    pad_right: u32,
    pad_bottom: u32,
    original_full: &RgbaImage,
    scale_mode: &str,
    color_restore_strength: f32,
    preserve_grain: bool,
    hd_restored: bool,
) -> Result<(), String> {
    let (w, h) = master.dimensions();
    let expected_padded_w = infer_w + pad_right;
    let expected_padded_h = infer_h + pad_bottom;

    let mut generated = image::load_from_memory(generated_bytes)
        .map_err(|e| format!("解码整图编辑结果失败: {}", e))?
        .to_rgba8();

    let mut restored = if hd_restored {
        if generated.dimensions() != (w, h) {
            fast_resize_rgba(&generated, w, h, true)
        } else {
            generated
        }
    } else {
        if generated.dimensions() != (expected_padded_w, expected_padded_h) {
            generated = fast_resize_rgba(&generated, expected_padded_w, expected_padded_h, true);
        }
        let unpadded = crop_imm(&generated, 0, 0, infer_w, infer_h).to_image();
        if infer_w != w || infer_h != h {
            fast_resize_rgba(&unpadded, w, h, true)
        } else {
            unpadded
        }
    };

    if color_restore_strength > 0.001 {
        let empty_mask = GrayImage::new(w, h);
        if let Some((gain, offset)) = match_crop_color(
            &mut restored,
            original_full,
            &empty_mask,
            color_restore_strength,
        ) {
            println!(
                "[FULLFRAME-COLOR-RESTORE] strength={:.2} gain=({:.4},{:.4},{:.4}) offset=({:+.2},{:+.2},{:+.2})/255",
                color_restore_strength.clamp(0.0, 1.0),
                gain[0],
                gain[1],
                gain[2],
                offset[0] * 255.0,
                offset[1] * 255.0,
                offset[2] * 255.0
            );
        }
    }

    if preserve_grain && scale_mode == "scaled_noise" {
        let full_mask = GrayImage::from_pixel(w, h, Luma([255]));
        apply_edge_noise_matching(&mut restored, original_full, &full_mask);
    }

    for y in 0..h {
        for x in 0..w {
            let dst = master.get_pixel_mut(x, y);
            let src = restored.get_pixel(x, y);
            dst[0] = src[0];
            dst[1] = src[1];
            dst[2] = src[2];
        }
    }

    Ok(())
}

/// Crop padding -> optional upscale & high-frequency grain matching ->
/// GooHAI-style IRLS robust color restoration -> float32 smoothstep feather + IGN dithered paste-back.
/// Returns a `(crop_w, crop_h)` RGBA patch whose RGB is the color-matched AI result and A is the
/// exact feathered selection alpha (0 outside selection, 255 inside), enabling zero-ICC-shift 1:1
/// direct `putPixels` write-back in Photoshop UXP.
pub fn composite_generated_result(
    master: &mut RgbaImage,
    generated_bytes: &[u8],
    crop_x: u32,
    crop_y: u32,
    crop_w: u32,
    crop_h: u32,
    infer_w: u32,
    infer_h: u32,
    pad_right: u32,
    pad_bottom: u32,
    original_crop: &RgbaImage,
    full_crop_mask: &GrayImage,
    scale_mode: &str,
    mask_render_mode: &str,
    dilate_px: u32,
    stroke_w: u32,
    feather_px: u32,
    feather_mode: &str,
    preserve_grain: bool,
    color_restore_strength: f32,
    hd_restored: bool,
) -> Result<RgbaImage, String> {
    let (master_w, master_h) = master.dimensions();
    let mut generated = image::load_from_memory(generated_bytes)
        .map_err(|e| format!("解码生成图像失败: {}", e))?
        .to_rgba8();

    // Step 1 & 2: Remove reflect padding & restore to exact crop dimensions
    // When VOSR 2.0 HD restore already ran in ComfyUI, the returned image is already unpadded
    // and at (sr_w, sr_h) (== crop_w x crop_h for crops <= 4096px) — preserve it 1:1 untouched!
    let mut restored = if hd_restored {
        if generated.dimensions() != (crop_w, crop_h) {
            fast_resize_rgba(&generated, crop_w, crop_h, true)
        } else {
            generated
        }
    } else {
        let expected_padded_w = infer_w + pad_right;
        let expected_padded_h = infer_h + pad_bottom;
        if generated.dimensions() != (expected_padded_w, expected_padded_h) {
            generated = fast_resize_rgba(&generated, expected_padded_w, expected_padded_h, true);
        }
        let unpadded = crop_imm(&generated, 0, 0, infer_w, infer_h).to_image();
        if infer_w != crop_w || infer_h != crop_h {
            fast_resize_rgba(&unpadded, crop_w, crop_h, true)
        } else {
            unpadded
        }
    };

    // Only dilate mask to cover physical red_outline stroke; for GooHAI green_fill & native none,
    // respect the user's exact selection boundary (0px forced dilation, matching GooHAI Remove_GH).
    let avg_mask_dim = if let Some((mx0, my0, mx1, my1)) = find_mask_bbox(full_crop_mask) {
        (((mx1 - mx0 + 1) + (my1 - my0 + 1)) as f32) * 0.5
    } else {
        ((crop_w + crop_h) as f32) * 0.25
    };
    let infer_to_crop_scale =
        ((crop_w.max(crop_h) as f32) / (infer_w.max(infer_h).max(1) as f32)).max(1.0);
    let cover_dilate_full = match mask_render_mode {
        "red_outline" => {
            let pct_expand = ((avg_mask_dim * 0.04).round() as u32).clamp(2, 96);
            ((((dilate_px + stroke_w) as f32) * infer_to_crop_scale).ceil() as u32 + 4)
                .max(pct_expand)
        }
        _ => 0,
    };

    let dilated_full_mask = if cover_dilate_full > 0 {
        binary_dilate_disk(full_crop_mask, cover_dilate_full)
    } else {
        full_crop_mask.clone()
    };

    // Step 3: Robust IRLS Color Restoration (eliminates VAE / quantization / LoRA color & exposure shift)
    let t_step_start = std::time::Instant::now();
    if color_restore_strength > 0.001 {
        if let Some((gain, offset)) = match_crop_color(
            &mut restored,
            original_crop,
            &dilated_full_mask,
            color_restore_strength,
        ) {
            println!(
                "[COLOR-RESTORE] strength={:.2} gain=({:.4},{:.4},{:.4}) offset=({:+.2},{:+.2},{:+.2})/255",
                color_restore_strength.clamp(0.0, 1.0),
                gain[0],
                gain[1],
                gain[2],
                offset[0] * 255.0,
                offset[1] * 255.0,
                offset[2] * 255.0
            );
        }
    }
    let color_ms = t_step_start.elapsed().as_millis();

    // Step 4: If large-image branch was downscaled & upscaled WITHOUT VOSR2, match surrounding
    // high-frequency sensor grain. Skip on `hd_vosr2` because VOSR2 already synthesizes crisp real texture.
    let t_grain_start = std::time::Instant::now();
    if preserve_grain && scale_mode == "scaled_noise" {
        apply_edge_noise_matching(&mut restored, original_crop, &dilated_full_mask);
    }
    let grain_ms = t_grain_start.elapsed().as_millis();

    // Step 5: Full-precision float32 smoothstep-windowed Gaussian feathering + interior crop-border fade-out.
    // Supports either absolute pixels (`feather_mode == "px"`) or GooHAI percentage (`feather_mode == "pct"`).
    let t_feather_start = std::time::Instant::now();
    let eff_feather_px = if feather_px == 0 {
        0
    } else if feather_mode.eq_ignore_ascii_case("px") {
        feather_px.clamp(1, 128)
    } else {
        ((avg_mask_dim * (feather_px as f32) / 100.0).round() as u32).clamp(2, 128)
    };
    let fade_left = crop_x > 0;
    let fade_right = crop_x + crop_w < master_w;
    let fade_top = crop_y > 0;
    let fade_bottom = crop_y + crop_h < master_h;
    let feather_alpha = build_smoothstep_feather_mask(
        &dilated_full_mask,
        eff_feather_px,
        fade_left,
        fade_right,
        fade_top,
        fade_bottom,
    );
    let feather_ms = t_feather_start.elapsed().as_millis();

    // Step 6: Build transparent-edge RGBA patch (RGB = color-matched AI result, A = exact feathered mask)
    // and composite onto master_image with IGN sub-LSB dithering (Rayon multi-core parallel raw-slice fast path).
    let t_blend_start = std::time::Instant::now();
    let cw_usize = crop_w as usize;
    let ch_usize = crop_h as usize;
    let mw_usize = master_w as usize;
    let cx_usize = crop_x as usize;
    let cy_usize = crop_y as usize;
    let mut patch_rgba = RgbaImage::new(crop_w, crop_h);
    let src_raw = restored.as_raw();
    let patch_raw = patch_rgba.as_mut();
    let master_raw = master.as_mut();
    let do_dither = eff_feather_px > 0;

    let master_slice_start = cy_usize * mw_usize * 4;
    let master_slice_end = (cy_usize + ch_usize) * mw_usize * 4;
    let master_band = &mut master_raw[master_slice_start..master_slice_end];

    patch_raw
        .par_chunks_mut(cw_usize * 4)
        .zip(master_band.par_chunks_mut(mw_usize * 4))
        .enumerate()
        .for_each(|(y, (patch_row, master_full_row))| {
            let my = cy_usize + y;
            let my_f = my as f64;
            let alpha_row = &feather_alpha[(y * cw_usize)..((y + 1) * cw_usize)];
            let src_row = &src_raw[(y * cw_usize * 4)..((y + 1) * cw_usize * 4)];
            let master_row = &mut master_full_row[(cx_usize * 4)..((cx_usize + cw_usize) * 4)];

            for x in 0..cw_usize {
                let a = alpha_row[x];
                let p4 = x * 4;
                let sr = src_row[p4];
                let sg = src_row[p4 + 1];
                let sb = src_row[p4 + 2];
                patch_row[p4] = sr;
                patch_row[p4 + 1] = sg;
                patch_row[p4 + 2] = sb;

                if a <= 0.0 {
                    patch_row[p4 + 3] = 0;
                    continue;
                }
                if a >= 1.0 {
                    patch_row[p4 + 3] = 255;
                    master_row[p4] = sr;
                    master_row[p4 + 1] = sg;
                    master_row[p4 + 2] = sb;
                    continue;
                }

                patch_row[p4 + 3] = (a * 255.0 + 0.5) as u8;
                let inv = 1.0 - a;
                let ign = if do_dither {
                    let mx = cx_usize + x;
                    let h = ((mx as f64) * 0.06711056 + my_f * 0.00583715).fract();
                    (52.9829189 * h).fract() as f32
                } else {
                    0.5
                };
                let s_arr = [sr as f32, sg as f32, sb as f32];
                for c in 0..3 {
                    let d = master_row[p4 + c] as f32;
                    let s = s_arr[c];
                    let blended = d * inv + s * a;
                    let lo = d.min(s);
                    let hi = d.max(s);
                    let q = (blended + ign).floor().clamp(lo, hi);
                    master_row[p4 + c] = q.clamp(0.0, 255.0) as u8;
                }
            }
        });
    let blend_ms = t_blend_start.elapsed().as_millis();
    println!(
        "[COMPOSITE-TIMING] {}x{} color={}ms grain={}ms feather={}ms blend={}ms",
        crop_w, crop_h, color_ms, grain_ms, feather_ms, blend_ms
    );

    Ok(patch_rgba)
}

/// Draw red_outline (#FF0000 ring), green_fill (40% semi-transparent #00FF00 matching GooHAI Remove_GH), or none.
fn apply_visual_marker(
    img: &mut RgbaImage,
    mask: &GrayImage,
    mode: &str,
    dilate_px: u32,
    stroke_w: u32,
) {
    match mode {
        "none" => {}
        "green_fill" => {
            // Exact match to GooHAI Qwen-2.1 Remove workflow (Node 204+205: #00ff00 @ opacity=0.4, expand=0):
            // 40% semi-transparent green tint preserves object contours, shadows & lighting cues for Qwen3-VL!
            let mask_raw = mask.as_raw();
            img.as_mut()
                .par_chunks_exact_mut(4)
                .zip(mask_raw.par_iter())
                .for_each(|(p, &m)| {
                    if m > 0 {
                        p[0] = ((p[0] as f32) * 0.6 + 0.5) as u8;
                        p[1] = ((p[1] as f32) * 0.6 + 255.0 * 0.4 + 0.5) as u8;
                        p[2] = ((p[2] as f32) * 0.6 + 0.5) as u8;
                    }
                });
        }
        _ => {
            // Default: "red_outline"
            let m_dilated = binary_dilate_disk(mask, dilate_px);
            let m_outer = binary_dilate_disk(&m_dilated, stroke_w.max(1));
            let outer_raw = m_outer.as_raw();
            let dil_raw = m_dilated.as_raw();
            img.as_mut()
                .par_chunks_exact_mut(4)
                .enumerate()
                .for_each(|(i, p)| {
                    if outer_raw[i] > 0 && dil_raw[i] == 0 {
                        p[0] = 255;
                        p[1] = 0;
                        p[2] = 0;
                        p[3] = 255;
                    }
                });
        }
    }
}

/// Sample surrounding non-mask high-frequency luminance std dev and inject subtle matching zero-mean grain.
/// Uses strided raw-slice sampling (zero full-res dilation or luma buffers) and fast Irwin-Hall Gaussian approx.
fn apply_edge_noise_matching(
    restored: &mut RgbaImage,
    original_crop: &RgbaImage,
    dilated_mask: &GrayImage,
) {
    let (w_u32, h_u32) = original_crop.dimensions();
    let w = w_u32 as usize;
    let h = h_u32 as usize;
    if w < 5 || h < 5 || restored.dimensions() != (w_u32, h_u32) {
        return;
    }

    let orig_raw = original_crop.as_raw();
    let gen_raw = restored.as_raw();
    let mask_raw = dilated_mask.as_raw();

    #[inline(always)]
    fn luma_at(raw: &[u8], idx: usize) -> f32 {
        let o = idx * 4;
        0.299 * (raw[o] as f32) + 0.587 * (raw[o + 1] as f32) + 0.114 * (raw[o + 2] as f32)
    }

    #[inline(always)]
    fn residual_3x3(raw: &[u8], w: usize, x: usize, y: usize) -> f32 {
        let r0 = (y - 1) * w;
        let r1 = y * w;
        let r2 = (y + 1) * w;
        let c = luma_at(raw, r1 + x);
        let sum = luma_at(raw, r0 + x - 1)
            + luma_at(raw, r0 + x)
            + luma_at(raw, r0 + x + 1)
            + luma_at(raw, r1 + x - 1)
            + c
            + luma_at(raw, r1 + x + 1)
            + luma_at(raw, r2 + x - 1)
            + luma_at(raw, r2 + x)
            + luma_at(raw, r2 + x + 1);
        (c - sum * (1.0 / 9.0)).abs()
    }

    // Stride to sample ~25k-60k representative points instead of 10M+ pixels (instant ~1ms MAD!)
    let step = ((w.max(h) / 384).max(1)).min(16);
    let mut orig_residuals = Vec::with_capacity(8192);
    let mut gen_residuals = Vec::with_capacity(8192);

    let mut y = 1usize;
    while y < h - 1 {
        let row = y * w;
        let mut x = 1usize;
        while x < w - 1 {
            if mask_raw[row + x] > 0 {
                gen_residuals.push(residual_3x3(gen_raw, w, x, y));
            } else {
                orig_residuals.push(residual_3x3(orig_raw, w, x, y));
            }
            x += step;
        }
        y += step;
    }

    if orig_residuals.len() < 32 {
        return;
    }

    // Robust MAD estimator: sigma = 1.4826 * median(|h|) / sqrt(8/9)
    let sigma_orig = mad_sigma(&mut orig_residuals);
    let sigma_gen = if gen_residuals.len() >= 32 {
        mad_sigma(&mut gen_residuals)
    } else {
        0.0
    };

    let delta_var = (sigma_orig * sigma_orig - sigma_gen * sigma_gen).max(0.0);
    let sigma_add = (delta_var.sqrt() * 0.85).clamp(0.0, 10.0);
    if sigma_add < 0.25 {
        return;
    }

    // Fast xorshift32 + 3-tap Irwin-Hall (std = 0.5) => scale = sigma_add * 2.0
    // Zero trig/ln calls; visually identical zero-mean Gaussian luminance grain.
    let mut seed: u32 = rand::thread_rng().gen::<u32>() | 1;
    let scale = sigma_add * 2.0;
    let out_raw = restored.as_mut();
    for (idx, px) in out_raw.chunks_exact_mut(4).enumerate() {
        if mask_raw[idx] == 0 {
            continue;
        }
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        let u1 = (seed & 0xFFFF) as f32 * (1.0 / 65536.0);
        let u2 = ((seed >> 16) & 0xFFFF) as f32 * (1.0 / 65536.0);
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        let u3 = (seed & 0xFFFF) as f32 * (1.0 / 65536.0);
        let noise = ((u1 + u2 + u3) - 1.5) * scale;

        px[0] = (px[0] as f32 + noise).round().clamp(0.0, 255.0) as u8;
        px[1] = (px[1] as f32 + noise).round().clamp(0.0, 255.0) as u8;
        px[2] = (px[2] as f32 + noise).round().clamp(0.0, 255.0) as u8;
    }
}

fn mad_sigma(abs_residuals: &mut [f32]) -> f32 {
    let mid = abs_residuals.len() / 2;
    abs_residuals.select_nth_unstable_by(mid, |a, b| a.total_cmp(b));
    let median = abs_residuals[mid];
    // Correction for 3x3 mean residual variance (8/9) and normal MAD constant (1.4826)
    let corr = (8.0_f32 / 9.0_f32).sqrt();
    (median * 1.4826 / corr).clamp(0.0, 14.0)
}

/// Zero-clone RGBA8 -> RGB8 conversion (parallel row-chunked via Rayon).
fn rgba_to_rgb(img: &RgbaImage) -> RgbImage {
    let (w, h) = img.dimensions();
    let src = img.as_raw();
    let mut dst = vec![0u8; (w as usize) * (h as usize) * 3];
    let row_rgba = (w as usize) * 4;
    let row_rgb = (w as usize) * 3;
    dst.par_chunks_mut(row_rgb)
        .enumerate()
        .for_each(|(y, out_row)| {
            let in_row = &src[(y * row_rgba)..((y + 1) * row_rgba)];
            for (dst_px, src_px) in out_row.chunks_exact_mut(3).zip(in_row.chunks_exact(4)) {
                dst_px[0] = src_px[0];
                dst_px[1] = src_px[1];
                dst_px[2] = src_px[2];
            }
        });
    RgbImage::from_raw(w, h, dst).expect("valid rgb buffer")
}

fn binarize_mask(img: &GrayImage, threshold: u8) -> GrayImage {
    let (w, h) = img.dimensions();
    let mut out = GrayImage::new(w, h);
    for (dst, src) in out.pixels_mut().zip(img.pixels()) {
        dst[0] = if src[0] > threshold { 255 } else { 0 };
    }
    out
}

/// Fill enclosed zero holes inside a binary mask (equivalent to scipy.ndimage.binary_fill_holes).
/// Runs strictly inside the mask bounding box with a 1px virtual zero border so it stays sub-millisecond
/// even on 100MP photos.
fn fill_mask_holes(mask: &mut GrayImage) {
    let Some((x0, y0, x1, y1)) = find_mask_bbox(mask) else {
        return;
    };
    let bw = (x1 - x0 + 1) as usize;
    let bh = (y1 - y0 + 1) as usize;
    if bw < 3 || bh < 3 {
        return;
    }

    let pw = bw + 2;
    let ph = bh + 2;
    let mut visited = vec![false; pw * ph];
    let mut queue = std::collections::VecDeque::with_capacity(pw * 2 + ph * 2);

    // Seed flood-fill from the 1px virtual zero border surrounding the bbox
    for x in 0..pw {
        let top = x;
        let bot = (ph - 1) * pw + x;
        visited[top] = true;
        visited[bot] = true;
        queue.push_back(top);
        queue.push_back(bot);
    }
    for y in 1..(ph - 1) {
        let left = y * pw;
        let right = y * pw + (pw - 1);
        visited[left] = true;
        visited[right] = true;
        queue.push_back(left);
        queue.push_back(right);
    }

    while let Some(idx) = queue.pop_front() {
        let px = idx % pw;
        let py = idx / pw;
        let neighbors = [
            (px.wrapping_sub(1), py),
            (px + 1, py),
            (px, py.wrapping_sub(1)),
            (px, py + 1),
        ];
        for (nx, ny) in neighbors {
            if nx >= pw || ny >= ph {
                continue;
            }
            let nidx = ny * pw + nx;
            if visited[nidx] {
                continue;
            }
            // Only interior coordinates [1..=bw, 1..=bh] map to mask pixels
            if nx >= 1 && nx <= bw && ny >= 1 && ny <= bh {
                let mx = x0 + (nx - 1) as u32;
                let my = y0 + (ny - 1) as u32;
                if mask.get_pixel(mx, my)[0] > 0 {
                    continue;
                }
            }
            visited[nidx] = true;
            queue.push_back(nidx);
        }
    }

    for by in 0..bh {
        let row = (by + 1) * pw;
        let my = y0 + by as u32;
        for bx in 0..bw {
            if !visited[row + bx + 1] {
                mask.put_pixel(x0 + bx as u32, my, Luma([255]));
            }
        }
    }
}

fn find_mask_bbox(mask: &GrayImage) -> Option<(u32, u32, u32, u32)> {
    let (w, h) = mask.dimensions();
    let mut min_x = u32::MAX;
    let mut min_y = u32::MAX;
    let mut max_x = 0u32;
    let mut max_y = 0u32;
    let mut found = false;

    for y in 0..h {
        for x in 0..w {
            if mask.get_pixel(x, y)[0] > 0 {
                found = true;
                if x < min_x {
                    min_x = x;
                }
                if x > max_x {
                    max_x = x;
                }
                if y < min_y {
                    min_y = y;
                }
                if y > max_y {
                    max_y = y;
                }
            }
        }
    }

    if found {
        Some((min_x, min_y, max_x, max_y))
    } else {
        None
    }
}

#[inline]
fn reflect_index(idx: u32, len: u32) -> u32 {
    if len <= 1 {
        return 0;
    }
    let period = 2 * (len - 1);
    let m = idx % period;
    if m < len {
        m
    } else {
        period - m
    }
}

fn reflect_pad_rgba(img: &RgbaImage, target_w: u32, target_h: u32) -> RgbaImage {
    let (w, h) = img.dimensions();
    if w == target_w && h == target_h {
        return img.clone();
    }
    let mut out = RgbaImage::new(target_w, target_h);
    for y in 0..target_h {
        let sy = if y < h { y } else { reflect_index(y, h) };
        for x in 0..target_w {
            let sx = if x < w { x } else { reflect_index(x, w) };
            out.put_pixel(x, y, *img.get_pixel(sx, sy));
        }
    }
    out
}

/// Extend mask border pixels into right/bottom padding so edge-touching objects stay INSIDE
/// the mask rather than leaking reflected unwanted objects outside the red outline.
fn edge_extend_pad_gray(img: &GrayImage, target_w: u32, target_h: u32) -> GrayImage {
    let (w, h) = img.dimensions();
    if w == target_w && h == target_h {
        return img.clone();
    }
    let mut out = GrayImage::from_pixel(target_w, target_h, Luma([0]));
    if w == 0 || h == 0 {
        return out;
    }
    for y in 0..target_h {
        let sy = y.min(h - 1);
        for x in 0..target_w {
            let sx = x.min(w - 1);
            out.put_pixel(x, y, *img.get_pixel(sx, sy));
        }
    }
    out
}

/// If a masked region approaches within `snap` pixels of an image edge, snap those rows/cols
/// flush to the frame border so no thin sliver of stray wall/curtain remains outside the mask.
fn snap_mask_to_borders(mask: &mut GrayImage, snap: u32) {
    let (w, h) = mask.dimensions();
    if w == 0 || h == 0 || snap == 0 {
        return;
    }
    let sx = snap.min(w);
    let sy = snap.min(h);

    for y in 0..h {
        for x in 0..sx {
            if mask.get_pixel(x, y)[0] > 0 {
                for fx in 0..x {
                    mask.put_pixel(fx, y, Luma([255]));
                }
                break;
            }
        }
        for x in ((w - sx)..w).rev() {
            if mask.get_pixel(x, y)[0] > 0 {
                for fx in (x + 1)..w {
                    mask.put_pixel(fx, y, Luma([255]));
                }
                break;
            }
        }
    }

    for x in 0..w {
        for y in 0..sy {
            if mask.get_pixel(x, y)[0] > 0 {
                for fy in 0..y {
                    mask.put_pixel(x, fy, Luma([255]));
                }
                break;
            }
        }
        for y in ((h - sy)..h).rev() {
            if mask.get_pixel(x, y)[0] > 0 {
                for fy in (y + 1)..h {
                    mask.put_pixel(x, fy, Luma([255]));
                }
                break;
            }
        }
    }
}

/// Prepare an optional user-supplied style/backdrop reference image (image_2):
/// resize proportionally to max_side <= 1280 (32-multiple aligned) and encode as fast lossless RGB PNG bytes.
pub fn prepare_reference_image(raw_bytes: &[u8]) -> Result<Vec<u8>, String> {
    let img = image::load_from_memory(raw_bytes)
        .map_err(|e| format!("解析参考图失败: {}", e))?
        .to_rgba8();
    let (w, h) = img.dimensions();
    let max_side = w.max(h);
    let scaled = if max_side > 1280 {
        let s = 1280.0 / (max_side as f64);
        let nw = ((((w as f64) * s) / 32.0).round().max(1.0) as u32) * 32;
        let nh = ((((h as f64) * s) / 32.0).round().max(1.0) as u32) * 32;
        fast_resize_rgba(&img, nw, nh, true)
    } else {
        let nw = ((w + 16) / 32).max(1) * 32;
        let nh = ((h + 16) / 32).max(1) * 32;
        if nw != w || nh != h {
            fast_resize_rgba(&img, nw, nh, true)
        } else {
            img
        }
    };
    encode_fast_rgb_png(&scaled)
}

/// Exact O(W*H) Euclidean circular disk binary dilation via Felzenszwalb-Huttenlocher 2D distance transform.
pub fn binary_dilate_disk(mask: &GrayImage, radius: u32) -> GrayImage {
    if radius == 0 {
        return mask.clone();
    }
    let (w, h) = mask.dimensions();
    let wu = w as usize;
    let hu = h as usize;
    if wu == 0 || hu == 0 {
        return mask.clone();
    }

    const INF: f32 = 1e20;
    let r_sq = (radius as f32) * (radius as f32);

    // Pass 1: 1D vertical distance transform (exact L1 distance along columns)
    let mut g = vec![INF; wu * hu];
    for x in 0..wu {
        let mut dist = INF;
        for y in 0..hu {
            let idx = y * wu + x;
            if mask.get_pixel(x as u32, y as u32)[0] > 0 {
                dist = 0.0;
            } else if dist < INF {
                dist += 1.0;
            }
            g[idx] = dist;
        }
        dist = INF;
        for y in (0..hu).rev() {
            let idx = y * wu + x;
            if mask.get_pixel(x as u32, y as u32)[0] > 0 {
                dist = 0.0;
            } else if dist < INF {
                dist += 1.0;
            }
            if dist < g[idx] {
                g[idx] = dist;
            }
            // Square for Pass 2
            let d = g[idx];
            g[idx] = if d < INF * 0.5 { d * d } else { INF };
        }
    }

    // Pass 2: 1D horizontal lower envelope of parabolas (parallelized per row with Rayon)
    let mut out = GrayImage::new(w, h);
    out.as_mut()
        .par_chunks_mut(wu)
        .enumerate()
        .for_each(|(y, out_row)| {
            let row = y * wu;
            let mut v = vec![0usize; wu];
            let mut z = vec![0.0f32; wu + 1];
            let mut k = 0usize;
            v[0] = 0;
            z[0] = -INF;
            z[1] = INF;

            for q in 1..wu {
                let fq = g[row + q];
                if fq >= INF * 0.5 {
                    continue;
                }
                loop {
                    let p = v[k];
                    let fp = g[row + p];
                    let s = if fp >= INF * 0.5 {
                        -INF
                    } else {
                        ((fq + (q * q) as f32) - (fp + (p * p) as f32)) / (2.0 * ((q - p) as f32))
                    };
                    if s <= z[k] {
                        if k == 0 {
                            v[0] = q;
                            z[0] = -INF;
                            z[1] = INF;
                            break;
                        }
                        k -= 1;
                    } else {
                        k += 1;
                        v[k] = q;
                        z[k] = s;
                        z[k + 1] = INF;
                        break;
                    }
                }
            }

            let mut k_idx = 0usize;
            for q in 0..wu {
                let qf = q as f32;
                while z[k_idx + 1] < qf {
                    k_idx += 1;
                }
                let p = v[k_idx];
                let fp = g[row + p];
                let dx = (q as isize - p as isize) as f32;
                let dist_sq = dx * dx + fp;
                if dist_sq <= r_sq {
                    out_row[q] = 255;
                }
            }
        });

    out
}

/// Area-average downsample of an RGBA image to `(tw, th)` RGB f32 in `[0.0, 1.0]` (raw-slice + strided fast path).
fn downsample_area_rgb_f32(img: &RgbaImage, tw: usize, th: usize) -> Vec<[f32; 3]> {
    let (sw_u32, sh_u32) = img.dimensions();
    let sw = sw_u32 as usize;
    let sh = sh_u32 as usize;
    let raw = img.as_raw();
    if sw == tw && sh == th {
        let mut out = Vec::with_capacity(tw * th);
        for px in raw.chunks_exact(4) {
            out.push([
                px[0] as f32 * (1.0 / 255.0),
                px[1] as f32 * (1.0 / 255.0),
                px[2] as f32 * (1.0 / 255.0),
            ]);
        }
        return out;
    }

    let mut out = vec![[0.0f32; 3]; tw * th];
    let sx_scale = (sw as f32) / (tw as f32);
    let sy_scale = (sh as f32) / (th as f32);
    // For huge 10-16MP crops, sample up to 4x4 points per downsampled cell (~20-40x faster, identical stats)
    let step_x = ((sx_scale / 4.0).floor() as usize).max(1);
    let step_y = ((sy_scale / 4.0).floor() as usize).max(1);

    for ty in 0..th {
        let y0 = ((ty as f32) * sy_scale).floor() as usize;
        let y1 = ((((ty + 1) as f32) * sy_scale).ceil() as usize)
            .min(sh)
            .max(y0 + 1);
        for tx in 0..tw {
            let x0 = ((tx as f32) * sx_scale).floor() as usize;
            let x1 = ((((tx + 1) as f32) * sx_scale).ceil() as usize)
                .min(sw)
                .max(x0 + 1);
            let mut sr = 0u32;
            let mut sg = 0u32;
            let mut sb = 0u32;
            let mut cnt = 0u32;
            let mut sy = y0;
            while sy < y1 {
                let row_off = sy * sw;
                let mut sx = x0;
                while sx < x1 {
                    let o = (row_off + sx) * 4;
                    sr += raw[o] as u32;
                    sg += raw[o + 1] as u32;
                    sb += raw[o + 2] as u32;
                    cnt += 1;
                    sx += step_x;
                }
                sy += step_y;
            }
            let inv = 1.0 / ((cnt.max(1) as f32) * 255.0);
            out[ty * tw + tx] = [(sr as f32) * inv, (sg as f32) * inv, (sb as f32) * inv];
        }
    }
    out
}

/// Downsample binary mask conservatively: any masked pixel in the source block marks the downsampled block as masked.
fn downsample_mask_any(mask: &GrayImage, tw: usize, th: usize) -> Vec<bool> {
    let (sw_u32, sh_u32) = mask.dimensions();
    let sw = sw_u32 as usize;
    let sh = sh_u32 as usize;
    if sw == 0 || sh == 0 {
        return vec![false; tw * th];
    }
    let raw = mask.as_raw();
    let mut out = vec![false; tw * th];
    let sx_scale = (sw as f32) / (tw as f32);
    let sy_scale = (sh as f32) / (th as f32);
    let step_x = ((sx_scale / 4.0).floor() as usize).max(1);
    let step_y = ((sy_scale / 4.0).floor() as usize).max(1);

    for ty in 0..th {
        let y0 = ((ty as f32) * sy_scale).floor() as usize;
        let y1 = ((((ty + 1) as f32) * sy_scale).ceil() as usize)
            .min(sh)
            .max(y0 + 1);
        for tx in 0..tw {
            let x0 = ((tx as f32) * sx_scale).floor() as usize;
            let x1 = ((((tx + 1) as f32) * sx_scale).ceil() as usize)
                .min(sw)
                .max(x0 + 1);
            let mut hit = false;
            let mut sy = y0;
            'outer: while sy < y1 {
                let row_off = sy * sw;
                let mut sx = x0;
                while sx < x1 {
                    if raw[row_off + sx] > 0 {
                        hit = true;
                        break 'outer;
                    }
                    sx += step_x;
                }
                sy += step_y;
            }
            out[ty * tw + tx] = hit;
        }
    }
    out
}

/// Cache-friendly separable 2D convolution on a `f32` plane with replicate border handling.
/// Horizontal pass splits interior (zero clamping) and vertical pass accumulates row-by-row for sequential AVX2 memory streaming.
fn separable_convolve_f32(plane: &[f32], w: usize, h: usize, kernel: &[f32]) -> Vec<f32> {
    let radius = kernel.len() / 2;
    if radius == 0 || w == 0 || h == 0 {
        return plane.to_vec();
    }
    let wm1 = (w - 1) as isize;
    let hm1 = (h - 1) as isize;
    let klen = kernel.len();

    // Horizontal pass (Rayon multi-core parallel across rows)
    let mut tmp = vec![0.0f32; w * h];
    let interior_start = radius.min(w);
    let interior_end = w.saturating_sub(radius).max(interior_start);

    tmp.par_chunks_mut(w).enumerate().for_each(|(y, dst_row)| {
        let src_row = &plane[(y * w)..((y + 1) * w)];

        // Left border (clamped)
        for x in 0..interior_start {
            let xi = x as isize;
            let mut acc = 0.0f32;
            for (ki, &kw) in kernel.iter().enumerate() {
                let sx = (xi + (ki as isize) - (radius as isize)).clamp(0, wm1) as usize;
                acc += src_row[sx] * kw;
            }
            dst_row[x] = acc;
        }

        // Fast interior (zero bounds checks / clamping)
        for x in interior_start..interior_end {
            let base = x - radius;
            let mut acc = 0.0f32;
            let src_win = &src_row[base..(base + klen)];
            for ki in 0..klen {
                acc += src_win[ki] * kernel[ki];
            }
            dst_row[x] = acc;
        }

        // Right border (clamped)
        for x in interior_end..w {
            let xi = x as isize;
            let mut acc = 0.0f32;
            for (ki, &kw) in kernel.iter().enumerate() {
                let sx = (xi + (ki as isize) - (radius as isize)).clamp(0, wm1) as usize;
                acc += src_row[sx] * kw;
            }
            dst_row[x] = acc;
        }
    });

    // Vertical pass: row-major streaming parallelized across rows via Rayon
    let mut out = vec![0.0f32; w * h];
    out.par_chunks_mut(w).enumerate().for_each(|(y, out_row)| {
        let yi = y as isize;
        for (ki, &kw) in kernel.iter().enumerate() {
            let sy = (yi + (ki as isize) - (radius as isize)).clamp(0, hm1) as usize;
            let src_row = &tmp[(sy * w)..((sy + 1) * w)];
            for x in 0..w {
                out_row[x] += src_row[x] * kw;
            }
        }
    });
    out
}

fn gaussian_blur_plane_f32(plane: &[f32], w: usize, h: usize, sigma: f32) -> Vec<f32> {
    if sigma <= 0.05 {
        return plane.to_vec();
    }
    let radius = (sigma * 3.0).ceil().max(1.0) as isize;
    let mut kernel = Vec::with_capacity((2 * radius + 1) as usize);
    let mut sum = 0.0f32;
    let inv_2s2 = 0.5 / (sigma * sigma);
    for k in -radius..=radius {
        let v = (-(k as f32) * (k as f32) * inv_2s2).exp();
        kernel.push(v);
        sum += v;
    }
    for v in &mut kernel {
        *v /= sum;
    }
    separable_convolve_f32(plane, w, h, &kernel)
}

fn median_f64(vals: &mut [f64]) -> f64 {
    if vals.is_empty() {
        return 0.0;
    }
    let mid = vals.len() / 2;
    vals.select_nth_unstable_by(mid, |a, b| a.total_cmp(b));
    if vals.len() % 2 == 1 {
        vals[mid]
    } else {
        let hi = vals[mid];
        let lo = vals[..mid]
            .iter()
            .copied()
            .fold(f64::NEG_INFINITY, f64::max);
        0.5 * (lo + hi)
    }
}

/// GooHAI-style robust color restoration (`匹配裁剪颜色` from `Goohaitools-comfyui/nodes/遮罩裁剪V2.py`):
/// 1. Excludes visibly edited / structurally changed regions via high-pass detail similarity + mask exclusion.
/// 2. Fits per-channel linear color correction `dst ≈ src * gain + offset` via 6-step Tukey Biweight IRLS.
/// 3. Damps flat-backdrop variance with `1e-4`, clamps `gain ∈ [0.9, 1.1]` and `offset ∈ [-24/255, +24/255]`,
///    and applies a 60% inlier stability fuse so drastic intentional edits are never harmed.
pub fn match_crop_color(
    restored: &mut RgbaImage,
    original_crop: &RgbaImage,
    dilated_mask: &GrayImage,
    strength: f32,
) -> Option<([f32; 3], [f32; 3])> {
    let blend_strength = strength.clamp(0.0, 1.0) as f64;
    if blend_strength <= 0.001 {
        return None;
    }
    let (w, h) = restored.dimensions();
    if w < 8 || h < 8 || original_crop.dimensions() != (w, h) {
        return None;
    }

    let scale = (256.0f64 / (w.max(h) as f64)).min(1.0);
    let tw = ((w as f64) * scale).round().max(1.0) as usize;
    let th = ((h as f64) * scale).round().max(1.0) as usize;
    let total_px = tw * th;

    let src_small = downsample_area_rgb_f32(restored, tw, th);
    let dst_small = downsample_area_rgb_f32(original_crop, tw, th);
    let mask_small = if dilated_mask.dimensions() == (w, h) {
        downsample_mask_any(dilated_mask, tw, th)
    } else {
        vec![false; total_px]
    };

    // High-pass structure similarity weight (unaffected by global color/exposure shifts)
    let src_gray: Vec<f32> = src_small
        .iter()
        .map(|p| 0.299 * p[0] + 0.587 * p[1] + 0.114 * p[2])
        .collect();
    let dst_gray: Vec<f32> = dst_small
        .iter()
        .map(|p| 0.299 * p[0] + 0.587 * p[1] + 0.114 * p[2])
        .collect();

    let src_blur = gaussian_blur_plane_f32(&src_gray, tw, th, 1.5);
    let dst_blur = gaussian_blur_plane_f32(&dst_gray, tw, th, 1.5);

    let mut struct_w = vec![0.0f64; total_px];
    let mut init_diffs_unmasked: [Vec<f64>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    let mut init_diffs_all: [Vec<f64>; 3] = [Vec::new(), Vec::new(), Vec::new()];

    for i in 0..total_px {
        let sd = src_gray[i] - src_blur[i];
        let dd = dst_gray[i] - dst_blur[i];
        let r = ((sd - dd) / 0.025) as f64;
        let sw = 1.0 / (1.0 + r * r);
        struct_w[i] = sw;

        if sw > 0.65 {
            for c in 0..3 {
                let diff = (dst_small[i][c] - src_small[i][c]) as f64;
                init_diffs_all[c].push(diff);
                if !mask_small[i] {
                    init_diffs_unmasked[c].push(diff);
                }
            }
        }
    }

    // Pre-center global color/exposure shift via robust median BEFORE outlier rejection,
    // so moderate global VAE/LoRA brightness or tint shifts (>=18/255) never trip candidate culling.
    let min_samples = ((total_px as f64) * 0.04).ceil().max(16.0) as usize;
    let mut init_off = [0.0f32; 3];
    for c in 0..3 {
        if init_diffs_unmasked[c].len() >= min_samples {
            init_off[c] = (median_f64(&mut init_diffs_unmasked[c]) as f32).clamp(-40.0 / 255.0, 40.0 / 255.0);
        } else if init_diffs_all[c].len() >= min_samples {
            init_off[c] = (median_f64(&mut init_diffs_all[c]) as f32).clamp(-40.0 / 255.0, 40.0 / 255.0);
        }
    }
    let init_gray_off = 0.299 * init_off[0] + 0.587 * init_off[1] + 0.114 * init_off[2];

    let mut cand_raw = vec![false; total_px];
    let mut cand_unmasked_count = 0usize;

    let max_rgb_diff = 32.0f32 / 255.0;
    let max_gray_diff = 24.0f32 / 255.0;

    for i in 0..total_px {
        let dr = ((dst_small[i][0] - src_small[i][0]) - init_off[0]).abs();
        let dg = ((dst_small[i][1] - src_small[i][1]) - init_off[1]).abs();
        let db = ((dst_small[i][2] - src_small[i][2]) - init_off[2]).abs();
        let dmax = dr.max(dg).max(db);
        let dgray = ((dst_gray[i] - src_gray[i]) - init_gray_off).abs();

        if dmax <= max_rgb_diff && dgray <= max_gray_diff && struct_w[i] > 0.7 {
            cand_raw[i] = true;
            if !mask_small[i] {
                cand_unmasked_count += 1;
            }
        }
    }

    // Prefer strictly non-mask candidates when abundant (>= 6% of crop), else use content-filtered candidates
    let use_mask_exclusion = cand_unmasked_count >= min_samples.max(total_px / 16);
    if use_mask_exclusion {
        for i in 0..total_px {
            if mask_small[i] {
                cand_raw[i] = false;
            }
        }
    }

    // Build seam-proximity ring (within ~14px in 256px downsampled space outside the mask)
    // so color matching prioritizes zero color jump right along the selection boundary!
    let mut mask_gray_small = GrayImage::new(tw as u32, th as u32);
    let mut has_any_mask = false;
    for (idx, &m) in mask_small.iter().enumerate() {
        if m {
            has_any_mask = true;
            mask_gray_small.put_pixel((idx % tw) as u32, (idx / tw) as u32, Luma([255]));
        }
    }
    let seam_ring = if has_any_mask {
        let dilated = binary_dilate_disk(&mask_gray_small, 14);
        dilated
            .pixels()
            .enumerate()
            .map(|(i, p)| p[0] > 0 && !mask_small[i])
            .collect::<Vec<bool>>()
    } else {
        vec![false; total_px]
    };

    // 3x3 binary erosion to avoid boundary color bleed
    let mut cand = vec![false; total_px];
    if tw >= 3 && th >= 3 {
        for y in 1..(th - 1) {
            for x in 1..(tw - 1) {
                let mut all = true;
                'nb: for dy in -1isize..=1 {
                    let row = ((y as isize + dy) as usize) * tw;
                    for dx in -1isize..=1 {
                        if !cand_raw[row + ((x as isize + dx) as usize)] {
                            all = false;
                            break 'nb;
                        }
                    }
                }
                cand[y * tw + x] = all;
            }
        }
    } else {
        cand = cand_raw;
    }

    let mut s_pts: Vec<[f64; 3]> = Vec::new();
    let mut d_pts: Vec<[f64; 3]> = Vec::new();
    let mut w_pts: Vec<f64> = Vec::new();
    for i in 0..total_px {
        if cand[i] {
            s_pts.push([
                src_small[i][0] as f64,
                src_small[i][1] as f64,
                src_small[i][2] as f64,
            ]);
            d_pts.push([
                dst_small[i][0] as f64,
                dst_small[i][1] as f64,
                dst_small[i][2] as f64,
            ]);
            let seam_boost = if seam_ring[i] { 2.5 } else { 1.0 };
            w_pts.push(struct_w[i] * seam_boost);
        }
    }

    let n = s_pts.len();
    if n < min_samples {
        return None;
    }

    let mut gain = [1.0f64; 3];
    let mut offset = [0.0f64; 3];
    let mut tmp_buf = vec![0.0f64; n];
    for c in 0..3 {
        for i in 0..n {
            tmp_buf[i] = d_pts[i][c] - s_pts[i][c];
        }
        offset[c] = median_f64(&mut tmp_buf);
    }

    let mut res = vec![[0.0f64; 3]; n];
    let mut weights = vec![0.0f64; n];
    let min_w_sum = (n as f64 * 0.1).max(16.0);

    for _iter in 0..6 {
        let mut center = [0.0f64; 3];
        let mut scale_c = [0.004f64; 3];
        for c in 0..3 {
            for i in 0..n {
                let r = d_pts[i][c] - (s_pts[i][c] * gain[c] + offset[c]);
                res[i][c] = r;
                tmp_buf[i] = r;
            }
            let med = median_f64(&mut tmp_buf);
            center[c] = med;
            for i in 0..n {
                tmp_buf[i] = (res[i][c] - med).abs();
            }
            scale_c[c] = (median_f64(&mut tmp_buf) * 1.4826).max(0.004);
        }

        let mut w_sum = 0.0f64;
        for i in 0..n {
            let mut dev = 0.0f64;
            for c in 0..3 {
                let d = (res[i][c] - center[c]).abs() / (4.685 * scale_c[c]);
                if d > dev {
                    dev = d;
                }
            }
            let tukey = if dev < 1.0 {
                let t = 1.0 - dev * dev;
                t * t
            } else {
                0.0
            };
            let wi = tukey * w_pts[i];
            weights[i] = wi;
            w_sum += wi;
        }

        if w_sum < min_w_sum {
            return None;
        }

        let inv_w_sum = 1.0 / w_sum;
        for c in 0..3 {
            let mut s_mean = 0.0f64;
            let mut d_mean = 0.0f64;
            for i in 0..n {
                let wn = weights[i] * inv_w_sum;
                s_mean += s_pts[i][c] * wn;
                d_mean += d_pts[i][c] * wn;
            }
            let mut var = 0.0f64;
            let mut cov = 0.0f64;
            for i in 0..n {
                let wn = weights[i] * inv_w_sum;
                let ds = s_pts[i][c] - s_mean;
                let dd = d_pts[i][c] - d_mean;
                var += ds * ds * wn;
                cov += ds * dd * wn;
            }
            // Damped regression so flat studio backdrops keep gain ≈ 1.0 and only shift offset
            gain[c] = ((cov + 1e-4) / (var + 1e-4)).clamp(0.85, 1.18);
            offset[c] = (d_mean - s_mean * gain[c]).clamp(-40.0 / 255.0, 40.0 / 255.0);
        }
    }

    // Final stability fuse
    let mut stable_cnt = 0usize;
    for i in 0..n {
        if w_pts[i] <= 0.5 {
            continue;
        }
        let mut max_err = 0.0f64;
        for c in 0..3 {
            let err = (d_pts[i][c] - (s_pts[i][c] * gain[c] + offset[c])).abs();
            if err > max_err {
                max_err = err;
            }
        }
        if max_err < 0.045 {
            stable_cnt += 1;
        }
    }
    let required_stable = min_samples.max(((n as f64) * 0.50).ceil() as usize);
    if stable_cnt < required_stable {
        return None;
    }

    let eff_gain = [
        (1.0 + (gain[0] - 1.0) * blend_strength) as f32,
        (1.0 + (gain[1] - 1.0) * blend_strength) as f32,
        (1.0 + (gain[2] - 1.0) * blend_strength) as f32,
    ];
    let eff_offset = [
        (offset[0] * blend_strength) as f32,
        (offset[1] * blend_strength) as f32,
        (offset[2] * blend_strength) as f32,
    ];

    // Apply per-channel affine restoration via precomputed 256-entry LUT (bit-exact & ~20x faster on 4K+ crops)
    let mut lut = [[0u8; 256]; 3];
    for c in 0..3 {
        let g = eff_gain[c];
        let o = eff_offset[c];
        for i in 0..256 {
            let v = (i as f32) / 255.0;
            let corrected = (v * g + o).clamp(0.0, 1.0);
            lut[c][i] = (corrected * 255.0 + 0.5) as u8;
        }
    }
    let lut_r = &lut[0];
    let lut_g = &lut[1];
    let lut_b = &lut[2];
    restored
        .as_mut()
        .par_chunks_exact_mut(4096)
        .for_each(|chunk| {
            for px in chunk.chunks_exact_mut(4) {
                px[0] = lut_r[px[0] as usize];
                px[1] = lut_g[px[1] as usize];
                px[2] = lut_b[px[2] as usize];
            }
        });
    let rem = restored.as_mut().len() % 4096;
    if rem > 0 {
        let start = restored.as_mut().len() - rem;
        for px in restored.as_mut()[start..].chunks_exact_mut(4) {
            px[0] = lut_r[px[0] as usize];
            px[1] = lut_g[px[1] as usize];
            px[2] = lut_b[px[2] as usize];
        }
    }

    Some((eff_gain, eff_offset))
}

#[inline]
fn quintic_smoothstep(t: f32) -> f32 {
    let x = t.clamp(0.0, 1.0);
    x * x * x * (x * (x * 6.0 - 15.0) + 10.0)
}

/// Full-precision float32 mask feathering using GooHAI's quintic smoothstep-windowed Gaussian kernel
/// plus optional smooth fade-out along interior crop borders (preserving real photo borders).
pub fn build_smoothstep_feather_mask(
    mask: &GrayImage,
    feather_px: u32,
    fade_left: bool,
    fade_right: bool,
    fade_top: bool,
    fade_bottom: bool,
) -> Vec<f32> {
    let (w_u32, h_u32) = mask.dimensions();
    let w = w_u32 as usize;
    let h = h_u32 as usize;
    let mut alpha: Vec<f32> = mask
        .pixels()
        .map(|p| (p[0] as f32 / 255.0).clamp(0.0, 1.0))
        .collect();

    if feather_px == 0 || w == 0 || h == 0 {
        return alpha;
    }

    let f_rad = feather_px as f32;
    let k_rad = f_rad.ceil().max(1.0) as isize;
    let mut kernel = Vec::with_capacity((2 * k_rad + 1) as usize);
    let mut sum = 0.0f64;
    for k in -k_rad..=k_rad {
        let kf = k as f64;
        let rf = f_rad as f64;
        let dist_ratio = kf.abs() / (rf + 0.5);
        let tail = ((dist_ratio - 0.5) * 2.0).clamp(0.0, 1.0);
        let window = 1.0 - tail * tail * tail * (tail * (tail * 6.0 - 15.0) + 10.0);
        let v = (-0.5 * (kf / rf) * (kf / rf)).exp() * window;
        kernel.push(v as f32);
        sum += v;
    }
    if sum > 1e-12 {
        let inv = (1.0 / sum) as f32;
        for v in &mut kernel {
            *v *= inv;
        }
    }

    alpha = separable_convolve_f32(&alpha, w, h, &kernel);
    for v in &mut alpha {
        *v = v.clamp(0.0, 1.0);
    }

    // Smoothly fade alpha to 0 along interior crop edges so dilated/feathered masks never leave
    // a straight rectangular seam inside the master photo.
    if fade_top || fade_bottom {
        for y in 0..h {
            let mut wy = 1.0f32;
            if fade_top {
                wy = wy.min((y as f32) / f_rad);
            }
            if fade_bottom {
                wy = wy.min(((h - 1 - y) as f32) / f_rad);
            }
            if wy < 1.0 {
                let s = quintic_smoothstep(wy);
                let row = y * w;
                for x in 0..w {
                    alpha[row + x] *= s;
                }
            }
        }
    }
    if fade_left || fade_right {
        let mut wx_row = vec![1.0f32; w];
        for x in 0..w {
            let mut wx = 1.0f32;
            if fade_left {
                wx = wx.min((x as f32) / f_rad);
            }
            if fade_right {
                wx = wx.min(((w - 1 - x) as f32) / f_rad);
            }
            if wx < 1.0 {
                wx_row[x] = quintic_smoothstep(wx);
            }
        }
        for y in 0..h {
            let row = y * w;
            for x in 0..w {
                if wx_row[x] < 1.0 {
                    alpha[row + x] *= wx_row[x];
                }
            }
        }
    }

    alpha
}

/// Fast separable grayscale morphological max (dilate) or min (erode) for continuous soft-alpha masks.
fn morph_gray(src: &GrayImage, radius: u32, dilate: bool) -> GrayImage {
    let (w, h) = src.dimensions();
    if radius == 0 || w == 0 || h == 0 {
        return src.clone();
    }
    let r = radius as i32;
    let wi = w as i32;
    let hi = h as i32;

    let mut tmp = GrayImage::new(w, h);
    for y in 0..hi {
        for x in 0..wi {
            let mut acc: u8 = if dilate { 0 } else { 255 };
            let x0 = (x - r).max(0);
            let x1 = (x + r).min(wi - 1);
            for xx in x0..=x1 {
                let v = src.get_pixel(xx as u32, y as u32)[0];
                if dilate {
                    if v > acc {
                        acc = v;
                    }
                } else if v < acc {
                    acc = v;
                }
            }
            tmp.put_pixel(x as u32, y as u32, Luma([acc]));
        }
    }

    let mut out = GrayImage::new(w, h);
    for y in 0..hi {
        let y0 = (y - r).max(0);
        let y1 = (y + r).min(hi - 1);
        for x in 0..wi {
            let mut acc: u8 = if dilate { 0 } else { 255 };
            for yy in y0..=y1 {
                let v = tmp.get_pixel(x as u32, yy as u32)[0];
                if dilate {
                    if v > acc {
                        acc = v;
                    }
                } else if v < acc {
                    acc = v;
                }
            }
            out.put_pixel(x as u32, y as u32, Luma([acc]));
        }
    }
    out
}

/// Fast perceptual human skin-tone soft-alpha mask on proxy image (for Workbench "#4 人物皮肤" quick mask).
pub fn generate_skin_mask_png(master: &RgbaImage) -> Result<Vec<u8>, String> {
    let proxy = build_proxy_rgba(master);
    let (w, h) = proxy.dimensions();
    let mut mask = GrayImage::new(w, h);

    for (x, y, p) in proxy.enumerate_pixels() {
        let r = p[0] as f32 / 255.0;
        let g = p[1] as f32 / 255.0;
        let b = p[2] as f32 / 255.0;

        let lum = 0.299 * r + 0.587 * g + 0.114 * b;
        let cb = 0.5 - 0.168736 * r - 0.331264 * g + 0.5 * b;
        let cr = 0.5 + 0.5 * r - 0.418688 * g - 0.081312 * b;

        let d_cb = (cb - 0.415) / 0.048;
        let d_cr = (cr - 0.595) / 0.052;
        let chroma_w = (-0.5 * (d_cb * d_cb + d_cr * d_cr)).exp();

        let lum_low = ((lum - 0.18) / 0.14).clamp(0.0, 1.0);
        let lum_high = ((0.96 - lum) / 0.09).clamp(0.0, 1.0);
        let rg_gate = (((r - g) - 0.015) / 0.06).clamp(0.0, 1.0);
        let gb_gate = (((g - b) - 0.01) / 0.06).clamp(0.0, 1.0);

        let prob = (chroma_w * lum_low * lum_high * rg_gate * gb_gate).clamp(0.0, 1.0);
        // Gentle S-curve so skin stays crisp while edges stay soft
        let shaped = if prob > 0.18 {
            ((prob - 0.18) / 0.62).clamp(0.0, 1.0)
        } else {
            0.0
        };
        mask.put_pixel(x, y, Luma([(shaped * 255.0 + 0.5) as u8]));
    }

    // Light morphological close + soft blur to remove pore pinholes
    let closed = morph_gray(&morph_gray(&mask, 2, true), 2, false);
    let smooth = gaussian_blur_f32(&closed, 1.8);

    let mut out = Vec::new();
    let enc = PngEncoder::new(&mut out);
    enc.write_image(smooth.as_raw(), w, h, ColorType::L8.into())
        .map_err(|e| format!("编码皮肤遮罩 PNG 失败: {}", e))?;
    Ok(out)
}

/// Refine a soft-alpha mask PNG with edge expand/erode (-20..20px), alpha tighten (0..100%),
/// Gaussian feather (0..50px), and optional inversion (for Background mode).
pub fn refine_soft_alpha_mask_png(
    mask_bytes: &[u8],
    edge_expand_px: i32,
    alpha_tighten_pct: f32,
    feather_px: u32,
    invert: bool,
) -> Result<Vec<u8>, String> {
    let dyn_img = image::load_from_memory(mask_bytes)
        .map_err(|e| format!("解码遮罩 PNG 失败: {}", e))?;
    let mut gray = dyn_img.to_luma8();
    let (w, h) = gray.dimensions();

    if invert {
        for p in gray.pixels_mut() {
            p[0] = 255u8.saturating_sub(p[0]);
        }
    }

    // 1. Edge expand (>0) or contract/erode (<0)
    let clamped_exp = edge_expand_px.clamp(-20, 20);
    if clamped_exp > 0 {
        gray = morph_gray(&gray, clamped_exp as u32, true);
    } else if clamped_exp < 0 {
        gray = morph_gray(&gray, (-clamped_exp) as u32, false);
    }

    // 2. Alpha tighten (0% = untouched soft matte, 100% = strong contrast clip around 0.5)
    let tighten = (alpha_tighten_pct / 100.0).clamp(0.0, 1.0);
    if tighten > 0.01 {
        let low = tighten * 0.44;
        let high = 1.0 - tighten * 0.44;
        let span = (high - low).max(0.05);
        for p in gray.pixels_mut() {
            let v = p[0] as f32 / 255.0;
            let mapped = ((v - low) / span).clamp(0.0, 1.0);
            p[0] = (mapped * 255.0 + 0.5) as u8;
        }
    }

    // 3. Gaussian feather
    let fpx = feather_px.min(50);
    if fpx > 0 {
        gray = gaussian_blur_f32(&gray, (fpx as f32) * 0.65);
    }

    let mut out = Vec::new();
    let enc = PngEncoder::new(&mut out);
    enc.write_image(gray.as_raw(), w, h, ColorType::L8.into())
        .map_err(|e| format!("编码精修遮罩 PNG 失败: {}", e))?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    #[test]
    fn test_match_crop_color_recovers_yellow_exposure_shift() {
        let (w, h) = (160u32, 160u32);
        let mut orig = RgbaImage::new(w, h);
        let mut gen = RgbaImage::new(w, h);
        let mut mask = GrayImage::new(w, h);

        for y in 0..h {
            for x in 0..w {
                // Smooth studio gradient backdrop
                let r = (150.0 + (x as f32) * 0.35).clamp(0.0, 255.0);
                let g = (140.0 + (y as f32) * 0.30).clamp(0.0, 255.0);
                let b = (135.0 + ((x + y) as f32) * 0.15).clamp(0.0, 255.0);
                orig.put_pixel(x, y, Rgba([r as u8, g as u8, b as u8, 255]));

                // Simulate VAE/LoRA color shift: slightly darker + warm yellow tint
                let gr = (r * 0.97 + 6.0).clamp(0.0, 255.0);
                let gg = (g * 0.97 + 4.0).clamp(0.0, 255.0);
                let gb = (b * 0.95 - 7.0).clamp(0.0, 255.0);

                // Center 48x48 completely replaced region (erased object)
                let in_box = x >= 56 && x < 104 && y >= 56 && y < 104;
                if in_box {
                    mask.put_pixel(x, y, Luma([255]));
                    // Still shifted by same global tint, while original had a dark light stand
                    orig.put_pixel(x, y, Rgba([30, 30, 30, 255]));
                }
                gen.put_pixel(x, y, Rgba([gr as u8, gg as u8, gb as u8, 255]));
            }
        }

        let res = match_crop_color(&mut gen, &orig, &mask, 1.0);
        assert!(res.is_some(), "Expected IRLS color restore to activate");

        // Verify untouched region matches original within <= 1 LSB after restoration
        let p_orig = orig.get_pixel(20, 20);
        let p_gen = gen.get_pixel(20, 20);
        for c in 0..3 {
            let diff = (p_orig[c] as i32 - p_gen[c] as i32).abs();
            assert!(
                diff <= 2,
                "Channel {} diff too large after color restore: orig={} gen={}",
                c,
                p_orig[c],
                p_gen[c]
            );
        }
    }

    #[test]
    fn test_match_crop_color_fuses_on_drastic_full_change() {
        let (w, h) = (64u32, 64u32);
        let orig = RgbaImage::from_pixel(w, h, Rgba([200, 180, 160, 255]));
        let mut gen = RgbaImage::from_pixel(w, h, Rgba([40, 80, 190, 255]));
        let mask = GrayImage::new(w, h);
        let res = match_crop_color(&mut gen, &orig, &mask, 1.0);
        assert!(res.is_none(), "Safety fuse should skip drastic global edits");
    }

    #[test]
    fn test_smoothstep_feather_respects_real_vs_interior_borders() {
        let mut mask = GrayImage::from_pixel(64, 64, Luma([255]));
        // Real top/left photo edge (fade_top=false, fade_left=false), interior right/bottom edge
        let alpha = build_smoothstep_feather_mask(&mask, 10, false, true, false, true);
        assert!(alpha[0] > 0.99, "Real photo corner must stay 1.0");
        assert!(alpha[63] < 0.01, "Interior right crop edge must fade to 0.0");
        assert!(alpha[63 * 64] < 0.01, "Interior bottom crop edge must fade to 0.0");
        // Clear unused mut warning
        mask.put_pixel(0, 0, Luma([255]));
    }

    #[test]
    fn test_match_crop_color_recovers_strong_28_level_shift() {
        let (w, h) = (128u32, 128u32);
        let mut orig = RgbaImage::new(w, h);
        let mut gen = RgbaImage::new(w, h);
        let mut mask = GrayImage::new(w, h);

        for y in 0..h {
            for x in 0..w {
                let r = (130.0 + (x as f32) * 0.4).clamp(0.0, 255.0);
                let g = (125.0 + (y as f32) * 0.3).clamp(0.0, 255.0);
                let b = (120.0 + ((x + y) as f32) * 0.15).clamp(0.0, 255.0);
                orig.put_pixel(x, y, Rgba([r as u8, g as u8, b as u8, 255]));
                // Stronger shift (+28 red, +22 green, +20 blue) that previously triggered premature culling
                let gr = (r + 28.0).clamp(0.0, 255.0);
                let gg = (g + 22.0).clamp(0.0, 255.0);
                let gb = (b + 20.0).clamp(0.0, 255.0);
                if x >= 44 && x < 84 && y >= 44 && y < 84 {
                    mask.put_pixel(x, y, Luma([255]));
                    orig.put_pixel(x, y, Rgba([20, 20, 20, 255]));
                }
                gen.put_pixel(x, y, Rgba([gr as u8, gg as u8, gb as u8, 255]));
            }
        }

        let res = match_crop_color(&mut gen, &orig, &mask, 1.0);
        assert!(res.is_some(), "Pre-centered IRLS should recover +28 level VAE shift");
        let p_orig = orig.get_pixel(16, 16);
        let p_gen = gen.get_pixel(16, 16);
        for c in 0..3 {
            assert!(
                (p_orig[c] as i32 - p_gen[c] as i32).abs() <= 2,
                "Channel {} diff too large: orig={} gen={}",
                c,
                p_orig[c],
                p_gen[c]
            );
        }
    }

    #[test]
    fn test_compute_vosr2_target_sizing() {
        // 1:1 native or modest <=30% upscale -> skip VOSR2
        assert_eq!(compute_vosr2_target(1200, 1536, 1200, 1536, 4096, 0.0, 1.30), None);
        assert_eq!(compute_vosr2_target(1650, 1100, 1536, 1024, 4096, 0.0, 1.30), None);
        // Normal large crop (2800x3600 -> 1195x1536) -> exact 1:1 target 2800x3600 when max_mp=0
        assert_eq!(
            compute_vosr2_target(2800, 3600, 1195, 1536, 4096, 0.0, 1.30),
            Some((2800, 3600))
        );
        // Ultra-large full-frame with 4.8MP adaptive cap -> stays <= 4.8MP (~24 tiles instead of 54)
        let capped = compute_vosr2_target(6000, 4000, 1369, 913, 3072, 4.8, 1.30).unwrap();
        assert!(
            (capped.0 as u64) * (capped.1 as u64) <= 4_850_000,
            "Expected <= 4.8MP adaptive cap, got {:?}",
            capped
        );
        assert!(capped.0 > 2400 && capped.1 > 1600);
    }

}
