use fast_image_resize::images::Image as FirImage;
use fast_image_resize::{FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer};
use rayon::prelude::*;

/// Commercial retouching Chinese -> English semantic prompt mapping for SAM 3.1.
/// Passes English words directly through untouched.
pub fn translate_studio_prompt(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    // Exact phrase dictionary (concise broad category nouns work best with SAM 3.1 CLIP encoder)
    const DICT: &[(&str, &str)] = &[
        // 大面积布景 / 空间 / 织物
        ("背景纸", "backdrop"),
        ("背景墙", "wall"),
        ("纯背景", "background"),
        ("背景", "background"),
        ("墙面", "wall"),
        ("墙壁", "wall"),
        ("墙", "wall"),
        ("布幔/帘", "curtain"),
        ("布幔", "curtain"),
        ("纱幔", "curtain"),
        ("窗帘", "curtain"),
        ("帘子", "curtain"),
        ("幕布", "curtain"),
        ("桌布/布料", "tablecloth"),
        ("桌布", "tablecloth"),
        ("台布", "tablecloth"),
        ("布料", "fabric"),
        ("床单", "bedsheet"),
        ("被子", "quilt"),
        ("地面/地毯", "floor"),
        ("地板", "floor"),
        ("地面", "floor"),
        ("地毯", "carpet"),
        ("天花板", "ceiling"),
        ("天空", "sky"),
        ("草地", "grass"),
        ("水面", "water"),
        ("窗/门", "window"),
        ("窗户", "window"),
        ("门", "door"),
        ("家具", "furniture"),
        ("沙发", "sofa"),
        ("餐桌", "table"),
        ("桌子", "table"),
        ("椅子", "chair"),
        ("柜子", "cabinet"),
        ("展架", "shelf"),
        ("架子", "shelf"),
        ("服装", "clothes"),
        ("衣服", "clothes"),
        ("礼服", "dress"),
        ("裙子", "dress"),
        ("裤子", "pants"),
        ("围裙", "apron"),
        ("帽子", "hat"),
        ("鞋子", "shoes"),
        ("包包", "bag"),
        // 大类装饰 / 道具 / 棚拍穿帮
        ("装饰道具", "props"),
        ("道具装饰", "decorations"),
        ("小道具", "props"),
        ("道具", "props"),
        ("装饰", "decorations"),
        ("摆件", "decorations"),
        ("绿植花艺", "plants"),
        ("绿植", "plants"),
        ("植物", "plants"),
        ("花艺", "flowers"),
        ("鲜花", "flowers"),
        ("花束", "bouquet"),
        ("花墙", "flowers"),
        ("圣诞树", "christmas tree"),
        ("花", "flower"),
        ("灯具光源", "lamp"),
        ("灯具", "lamp"),
        ("串灯", "string lights"),
        ("台灯", "lamp"),
        ("蜡烛", "candle"),
        ("灯", "light"),
        ("文字LOGO", "text"),
        ("文字/标牌", "text"),
        ("标牌", "sign"),
        ("招牌", "sign"),
        ("水印", "watermark"),
        ("文字", "text"),
        ("电线插座", "wire"),
        ("电线", "wire"),
        ("电源线", "cable"),
        ("插座", "power outlet"),
        ("开关", "light switch"),
        ("棚拍穿帮", "tripod"),
        ("穿帮", "studio equipment"),
        ("灯架", "light stand"),
        ("三脚架", "tripod"),
        ("支架", "stand"),
        ("柔光箱", "softbox"),
        ("反光板", "reflector"),
        ("路人", "background person"),
        ("杂物", "clutter"),
        ("垃圾桶", "trash can"),
        ("垃圾", "trash"),
        ("空调", "air conditioner"),
        ("阴影反光", "shadow"),
        ("阴影", "shadow"),
        ("影子", "shadow"),
        ("反光", "reflection"),
        // 常见自由输入道具保留映射
        ("大叉子", "fork"),
        ("叉子", "fork"),
        ("蛋糕架", "cake stand"),
        ("蛋糕", "cake"),
        ("面包", "bread"),
        ("苹果", "apple"),
        ("篮子", "basket"),
        ("瓶子", "bottle"),
        ("杯子", "cup"),
        ("盘子", "plate"),
        ("箱子", "box"),
        ("盒子", "box"),
        ("气球", "balloon"),
        ("镜子", "mirror"),
        ("画框", "picture frame"),
        ("相框", "picture frame"),
        ("蝴蝶结", "bow"),
        // 人物（方便一键排除保护）
        ("纯人物", "person"),
        ("人物", "person"),
        ("人", "person"),
        ("头发", "hair"),
        ("人脸", "face"),
        ("皮肤", "skin"),
        ("眼镜", "glasses"),
    ];

    // Check direct full match first
    for &(zh, en) in DICT {
        if trimmed == zh {
            return en.to_string();
        }
    }

    // Split by Chinese/English commas or spaces and map each token
    let parts: Vec<&str> = trimmed
        .split(|c: char| c == ',' || c == '，' || c == '、' || c == ';' || c == '；')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();

    if parts.len() > 1 {
        let mapped: Vec<String> = parts.into_iter().map(translate_studio_prompt).collect();
        return mapped.join(", ");
    }

    // Substring match fallback if user writes e.g. "粉红桌布" or "红色大叉子"
    let has_cjk = trimmed.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c));
    if has_cjk {
        for &(zh, en) in DICT {
            if trimmed.contains(zh) {
                return en.to_string();
            }
        }
    }

    // Already English or custom open-vocabulary prompt
    trimmed.to_string()
}

pub fn resize_rgb8(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
) -> Result<Vec<u8>, String> {
    if src_w == dst_w && src_h == dst_h {
        return Ok(src.to_vec());
    }
    let mut src_buf = src.to_vec();
    let src_img = FirImage::from_slice_u8(src_w, src_h, &mut src_buf, PixelType::U8x3)
        .map_err(|e| format!("构造源 RGB 图像失败: {}", e))?;
    let mut dst_img = FirImage::new(dst_w, dst_h, PixelType::U8x3);
    let mut resizer = Resizer::new();
    let opts = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::Bilinear));
    resizer
        .resize(&src_img, &mut dst_img, Some(&opts))
        .map_err(|e| format!("缩放 RGB 图像失败: {}", e))?;
    Ok(dst_img.into_vec())
}

pub fn resize_gray8(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
) -> Result<Vec<u8>, String> {
    if src_w == dst_w && src_h == dst_h {
        return Ok(src.to_vec());
    }
    let mut src_buf = src.to_vec();
    let src_img = FirImage::from_slice_u8(src_w, src_h, &mut src_buf, PixelType::U8)
        .map_err(|e| format!("构造源灰度图失败: {}", e))?;
    let mut dst_img = FirImage::new(dst_w, dst_h, PixelType::U8);
    let mut resizer = Resizer::new();
    let opts = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::Bilinear));
    resizer
        .resize(&src_img, &mut dst_img, Some(&opts))
        .map_err(|e| format!("缩放灰度蒙版失败: {}", e))?;
    Ok(dst_img.into_vec())
}

/// Fast separable dilation (`expand_px > 0`) or erosion (`expand_px < 0`).
pub fn morph_expand_gray8(src: &[u8], w: usize, h: usize, expand_px: i32) -> Vec<u8> {
    if expand_px == 0 || w == 0 || h == 0 {
        return src.to_vec();
    }
    let r = expand_px.unsigned_abs().min(64) as usize;
    let dilate = expand_px > 0;

    let mut tmp = vec![0u8; w * h];
    tmp.par_chunks_mut(w).enumerate().for_each(|(y, out_row)| {
        let row = &src[y * w..(y + 1) * w];
        for x in 0..w {
            let x0 = x.saturating_sub(r);
            let x1 = (x + r).min(w - 1);
            let mut acc = row[x0];
            if dilate {
                for &v in &row[x0 + 1..=x1] {
                    if v > acc {
                        acc = v;
                    }
                }
            } else {
                for &v in &row[x0 + 1..=x1] {
                    if v < acc {
                        acc = v;
                    }
                }
            }
            out_row[x] = acc;
        }
    });

    let mut dst = vec![0u8; w * h];
    dst.par_chunks_mut(w).enumerate().for_each(|(y, out_row)| {
        let y0 = y.saturating_sub(r);
        let y1 = (y + r).min(h - 1);
        out_row.copy_from_slice(&tmp[y0 * w..(y0 + 1) * w]);
        for yy in (y0 + 1)..=y1 {
            let srow = &tmp[yy * w..(yy + 1) * w];
            if dilate {
                for x in 0..w {
                    if srow[x] > out_row[x] {
                        out_row[x] = srow[x];
                    }
                }
            } else {
                for x in 0..w {
                    if srow[x] < out_row[x] {
                        out_row[x] = srow[x];
                    }
                }
            }
        }
    });
    dst
}

/// Fast 2-pass separable box blur approximating Gaussian feather in O(1) per pixel.
pub fn feather_gray8(src: &[u8], w: usize, h: usize, feather_px: f32) -> Vec<u8> {
    let r = feather_px.round().clamp(0.0, 64.0) as usize;
    if r == 0 || w == 0 || h == 0 {
        return src.to_vec();
    }
    let pass1 = box_blur_u8_once(src, w, h, r);
    let r2 = (r / 2).max(1);
    box_blur_u8_once(&pass1, w, h, r2)
}

fn box_blur_u8_once(src: &[u8], w: usize, h: usize, r: usize) -> Vec<u8> {
    let win = (2 * r + 1) as u32;
    let mut tmp = vec![0u8; w * h];

    tmp.par_chunks_mut(w).enumerate().for_each(|(y, out_row)| {
        let row = &src[y * w..(y + 1) * w];
        let mut sum: u32 = row[0] as u32 * (r as u32);
        for i in 0..=r {
            sum += row[i.min(w - 1)] as u32;
        }
        for x in 0..w {
            out_row[x] = ((sum + win / 2) / win).min(255) as u8;
            let add_x = (x + r + 1).min(w - 1);
            let sub_x = x.saturating_sub(r);
            sum = sum + row[add_x] as u32 - row[sub_x] as u32;
        }
    });

    let mut prefix = vec![0u32; (h + 1) * w];
    for y in 0..h {
        let prev = y * w;
        let curr = (y + 1) * w;
        let srow = &tmp[y * w..(y + 1) * w];
        for x in 0..w {
            prefix[curr + x] = prefix[prev + x] + srow[x] as u32;
        }
    }

    let mut dst = vec![0u8; w * h];
    dst.par_chunks_mut(w).enumerate().for_each(|(y, out_row)| {
        let y0 = y.saturating_sub(r);
        let y1 = (y + r + 1).min(h);
        let denom = (y1 - y0) as u32;
        let top = &prefix[y0 * w..(y0 + 1) * w];
        let bot = &prefix[y1 * w..(y1 + 1) * w];
        for x in 0..w {
            out_row[x] = (((bot[x] - top[x]) + denom / 2) / denom).min(255) as u8;
        }
    });
    dst
}

/// Morphological closing (dilate -> erode) + exterior BFS flood-fill to seal internal holes
/// inside patterned/glossy/textured objects (e.g. spotted gift boxes, striped fabrics, printed props).
pub fn close_and_fill_holes_gray8(src: &[u8], w: usize, h: usize, close_radius: i32) -> Vec<u8> {
    if w == 0 || h == 0 || src.len() != w * h {
        return src.to_vec();
    }
    // 1. Morphological closing bridges small surface cracks/gaps on patterned items
    let closed = if close_radius > 0 {
        let dil = morph_expand_gray8(src, w, h, close_radius);
        morph_expand_gray8(&dil, w, h, -close_radius)
    } else {
        src.to_vec()
    };

    // 2. Flood-fill exterior background from the 4 canvas borders (pixels < 128)
    let n = w * h;
    let mut outside = vec![false; n];
    let mut queue = std::collections::VecDeque::with_capacity(w * 2 + h * 2);

    let try_push = |idx: usize, outside: &mut [bool], queue: &mut std::collections::VecDeque<usize>| {
        if !outside[idx] && closed[idx] < 128 {
            outside[idx] = true;
            queue.push_back(idx);
        }
    };

    for x in 0..w {
        try_push(x, &mut outside, &mut queue);
        try_push((h - 1) * w + x, &mut outside, &mut queue);
    }
    for y in 0..h {
        try_push(y * w, &mut outside, &mut queue);
        try_push(y * w + (w - 1), &mut outside, &mut queue);
    }

    while let Some(idx) = queue.pop_front() {
        let x = idx % w;
        let y = idx / w;
        if x > 0 {
            let ni = idx - 1;
            if !outside[ni] && closed[ni] < 128 {
                outside[ni] = true;
                queue.push_back(ni);
            }
        }
        if x + 1 < w {
            let ni = idx + 1;
            if !outside[ni] && closed[ni] < 128 {
                outside[ni] = true;
                queue.push_back(ni);
            }
        }
        if y > 0 {
            let ni = idx - w;
            if !outside[ni] && closed[ni] < 128 {
                outside[ni] = true;
                queue.push_back(ni);
            }
        }
        if y + 1 < h {
            let ni = idx + w;
            if !outside[ni] && closed[ni] < 128 {
                outside[ni] = true;
                queue.push_back(ni);
            }
        }
    }

    // Any pixel NOT reachable from the exterior is either foreground or an enclosed hole -> fill solid!
    let mut out = closed;
    for i in 0..n {
        if !outside[i] && out[i] < 255 {
            out[i] = 255;
        }
    }
    out
}
