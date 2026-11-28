"""VOSR2 inference contract: bicubic pre-scale, pad, encode, one-step denoise,
decode, color-align, crop -- with optional DiT/VAE tiling. See VOSR2.md
"Inference contract" and "Tiling".

`forward_flexible` (models/lightningdit.py) asserts a square input -- true of
every upstream tiled call (tiles are always cropped `lt_size x lt_size`), but
not of a whole non-square image's latent. To support arbitrary aspect ratios
without tiling, the untiled path additionally pads to a square before the DiT
call and crops back afterward; this is invisible in the output (still cropped
to the exact requested size) and only engages when tile_size == 0.
"""
import json
import logging
from pathlib import Path

import torch
import torch.nn.functional as F

import comfy.model_management
import comfy.utils

from .color import apply_color_alignment
from .tiled_vae import _gaussian_weights, _make_tile_grid

_DEFAULT_PERF_CFG = {
    "adaptive_vram": True,
    "vae_free_gb_high": 9.5,
    "vae_free_gb_mid": 5.0,
    "vae_tile_high": 768,
    "vae_tile_mid": 512,
    "vae_tile_low": 384,
    "dino_max_batch": 4,
    "dino_batch_free_gb_high": 4.0,
    "dino_batch_free_gb_mid": 2.5,
    "dino_offload_cpu_above_tiles": 16,
    "dit_max_batch": 2,
    "dit_batch_free_gb": 5.5,
    "reclaim_before_decode_gb": 4.0,
    "unload_dit_before_decode": True,
    "unload_after_run": True,
    "gpu_color_align_single_image": True,
}
_PERF_CFG_PATH = Path(__file__).resolve().parent / "vosr2_perf.json"


def _load_perf_cfg() -> dict:
    """Hot-reload VOSR2 hardware performance profile from `vosr2_perf.json` on each run."""
    cfg = dict(_DEFAULT_PERF_CFG)
    try:
        if _PERF_CFG_PATH.is_file():
            with open(_PERF_CFG_PATH, "r", encoding="utf-8") as f:
                raw = json.load(f)
            if isinstance(raw, dict):
                for k in _DEFAULT_PERF_CFG:
                    if k in raw:
                        cfg[k] = raw[k]
    except Exception as exc:
        logging.warning("[VOSR2] Failed to read %s (%s); using built-in defaults.", _PERF_CFG_PATH, exc)
    return cfg

AE_FACTOR = 8
DIT_PATCH_SIZE = 2
PAD_MULTIPLE = AE_FACTOR * DIT_PATCH_SIZE  # 16


def _pad_to_multiple(x: torch.Tensor, multiple: int):
    _, _, h, w = x.shape
    pad_h = (multiple - h % multiple) % multiple
    pad_w = (multiple - w % multiple) % multiple
    if pad_h == 0 and pad_w == 0:
        return x
    return F.pad(x, (0, pad_w, 0, pad_h), mode="reflect")


def _pad_to_square(x: torch.Tensor):
    _, _, h, w = x.shape
    side = max(h, w)
    pad_h, pad_w = side - h, side - w
    if pad_h == 0 and pad_w == 0:
        return x
    return F.pad(x, (0, pad_w, 0, pad_h), mode="reflect")


def _generate_noise(shape, seed: int, device, dtype) -> torch.Tensor:
    """One item's worth of noise per call; a local CPU Generator keeps global RNG state untouched."""
    generator = torch.Generator(device="cpu").manual_seed(seed)
    noise = torch.randn(shape, generator=generator, dtype=torch.float32)
    return noise.to(device=device, dtype=dtype)


def _generate_noise_batch(shape_per_item, seed: int, batch_size: int, device, dtype) -> torch.Tensor:
    return torch.stack([_generate_noise(shape_per_item, seed + i, device, dtype) for i in range(batch_size)], dim=0)


def _tile_params(tile_size: int, tile_overlap: int, lh: int, lw: int):
    """Pixel tile size/overlap -> latent-space, aligned to the DiT patch size."""
    lt_size = max((tile_size // AE_FACTOR // DIT_PATCH_SIZE) * DIT_PATCH_SIZE, DIT_PATCH_SIZE)
    lt_overlap = max(tile_overlap // AE_FACTOR, lt_size // 8)
    lt_size = min(lt_size, min(lh, lw))
    lt_overlap = min(lt_overlap, lt_size - 1)
    return lt_size, lt_overlap


def _resize_to_target(images_bhwc01: torch.Tensor, upscale: int, device) -> torch.Tensor:
    x = images_bhwc01.movedim(-1, 1).to(device)  # BCHW [0, 1]
    _, _, h, w = x.shape
    target_h, target_w = h * upscale, w * upscale
    return F.interpolate(x, size=(target_h, target_w), mode="bicubic").clamp(0.0, 1.0)


def _run_untiled_batch(model, resized01: torch.Tensor, seed: int, vae_tile_size: int, vae_tile_overlap: int) -> torch.Tensor:
    b, _, h, w = resized01.shape
    padded01 = _pad_to_multiple(resized01, PAD_MULTIPLE)
    padded01 = _pad_to_square(padded01)
    padded_pm1 = padded01 * 2.0 - 1.0

    lq_latent, latents_mean, latents_std = model.encode_tiled(padded_pm1, vae_tile_size, vae_tile_overlap)
    venc_fea = model.vision_features(padded01)

    noise = _generate_noise_batch(lq_latent.shape[1:], seed, b, lq_latent.device, lq_latent.dtype)
    sr_latent = model.denoise_one_step(lq_latent, noise, venc_fea)
    decoded_pm1 = model.decode_tiled(sr_latent, latents_mean, latents_std, vae_tile_size, vae_tile_overlap)

    return decoded_pm1[:, :, :h, :w]


def _count_dit_tiles(h: int, w: int, tile_size: int, tile_overlap: int) -> int:
    """Tiles a `run_vosr2` will submit to the DiT for one already-upscaled HxW image, for progress reporting."""
    padded_h = h + (-h) % PAD_MULTIPLE
    padded_w = w + (-w) % PAD_MULTIPLE
    lh, lw = padded_h // AE_FACTOR, padded_w // AE_FACTOR
    lt_size, lt_overlap = _tile_params(tile_size, tile_overlap, lh, lw)
    if lh <= lt_size and lw <= lt_size:
        return 1
    return len(_make_tile_grid(lh, lt_size, lt_overlap)) * len(_make_tile_grid(lw, lt_size, lt_overlap))


def _adaptive_vae_tile(device, requested_tile: int, requested_overlap: int, perf: dict):
    """Adapt FP32 VAE tile size to live free VRAM based on `vosr2_perf.json`."""
    if requested_tile <= 0 or not perf.get("adaptive_vram", True):
        return requested_tile, requested_overlap
    try:
        free_gb = comfy.model_management.get_free_memory(device) / (1024 ** 3)
    except Exception:
        free_gb = 6.0
    if free_gb >= float(perf["vae_free_gb_high"]):
        eff_tile = max(requested_tile, int(perf["vae_tile_high"]))
        eff_tile = min(eff_tile, int(perf["vae_tile_high"]))
    elif free_gb >= float(perf["vae_free_gb_mid"]):
        eff_tile = min(requested_tile, int(perf["vae_tile_mid"]))
    else:
        eff_tile = min(requested_tile, int(perf["vae_tile_low"]))
    eff_tile = max(256, (eff_tile // 64) * 64)
    eff_overlap = min(max(32, (requested_overlap // 8) * 8), eff_tile // 4)
    return eff_tile, eff_overlap


def _run_tiled_single(model, resized01: torch.Tensor, seed: int, tile_size: int, tile_overlap: int,
                       vae_tile_size: int, vae_tile_overlap: int, pbar: comfy.utils.ProgressBar = None,
                       perf: dict = None) -> torch.Tensor:
    """Latent-space tiled DiT inference for one image (B=1) with config-driven VRAM adaptive scheduling."""
    perf = perf or _load_perf_cfg()
    _, _, h, w = resized01.shape
    device = resized01.device
    padded01 = _pad_to_multiple(resized01, PAD_MULTIPLE)
    padded_pm1 = padded01 * 2.0 - 1.0

    enc_tile, enc_overlap = _adaptive_vae_tile(device, vae_tile_size, vae_tile_overlap, perf)
    lq_latent, latents_mean, latents_std = model.encode_tiled(padded_pm1, enc_tile, enc_overlap)
    del padded_pm1
    _, lc, lh, lw = lq_latent.shape
    lt_size, lt_overlap = _tile_params(tile_size, tile_overlap, lh, lw)

    if lh <= lt_size and lw <= lt_size:
        lq_sq = _pad_to_square(lq_latent)
        venc_fea = model.vision_features(padded01)
        noise = _generate_noise(lq_sq.shape[1:], seed, lq_sq.device, lq_sq.dtype).unsqueeze(0)
        sr_latent = model.denoise_one_step(lq_sq, noise, venc_fea)[:, :, :lh, :lw]
        del lq_sq, venc_fea, noise, lq_latent, padded01
        if pbar is not None:
            pbar.update_absolute(pbar.current + 1)
    else:
        h_pos = _make_tile_grid(lh, lt_size, lt_overlap)
        w_pos = _make_tile_grid(lw, lt_size, lt_overlap)
        coords = [(hi, wi) for hi in h_pos for wi in w_pos]
        g_weight = _gaussian_weights(lt_size, lt_size, lc, lq_latent.device)

        try:
            free_gb = comfy.model_management.get_free_memory(device) / (1024 ** 3)
        except Exception:
            free_gb = 4.0
        dino_max = max(1, int(perf["dino_max_batch"]))
        if not perf.get("adaptive_vram", True):
            dino_bs = dino_max
        elif free_gb >= float(perf["dino_batch_free_gb_high"]):
            dino_bs = dino_max
        elif free_gb >= float(perf["dino_batch_free_gb_mid"]):
            dino_bs = min(2, dino_max)
        else:
            dino_bs = 1
        offload_venc = len(coords) > int(perf["dino_offload_cpu_above_tiles"])
        dsize = getattr(model, "dinov2_size", 448)

        tile_venc = {}
        for start in range(0, len(coords), dino_bs):
            batch_coords = coords[start:start + dino_bs]
            crops = []
            for (hi, wi) in batch_coords:
                ph_s, pw_s = hi * AE_FACTOR, wi * AE_FACTOR
                ph_e = min((hi + lt_size) * AE_FACTOR, padded01.shape[2])
                pw_e = min((wi + lt_size) * AE_FACTOR, padded01.shape[3])
                c = F.interpolate(
                    padded01[:, :, ph_s:ph_e, pw_s:pw_e],
                    size=(dsize, dsize),
                    mode="bicubic",
                ).clamp(0.0, 1.0)
                crops.append(c)
            batch_in = torch.cat(crops, dim=0)
            batch_out = model.vision_features(batch_in)[0]
            del crops, batch_in
            for idx, key in enumerate(batch_coords):
                feat = batch_out[idx:idx + 1]
                tile_venc[key] = [feat.cpu() if offload_venc else feat]
            del batch_out

        del padded01

        noise = _generate_noise(lq_latent.shape[1:], seed, lq_latent.device, lq_latent.dtype).unsqueeze(0)
        z = noise

        try:
            free_gb_dit = comfy.model_management.get_free_memory(device) / (1024 ** 3)
        except Exception:
            free_gb_dit = 4.0
        dit_max = max(1, int(perf["dit_max_batch"]))
        if not perf.get("adaptive_vram", True):
            dit_bs = dit_max
        elif free_gb_dit >= float(perf["dit_batch_free_gb"]):
            dit_bs = dit_max
        else:
            dit_bs = 1

        u_acc = torch.zeros_like(lq_latent)
        w_acc = torch.zeros_like(lq_latent)
        for start in range(0, len(coords), dit_bs):
            batch_coords = coords[start:start + dit_bs]
            inp_list = []
            venc_list = []
            for (hi, wi) in batch_coords:
                he, we = hi + lt_size, wi + lt_size
                inp_list.append(torch.cat([lq_latent[:, :, hi:he, wi:we], z[:, :, hi:he, wi:we]], dim=1))
                venc_list.append(tile_venc.pop((hi, wi))[0])
            inp_batch = torch.cat(inp_list, dim=0) if len(inp_list) > 1 else inp_list[0]
            venc_batch = [torch.cat(venc_list, dim=0) if len(venc_list) > 1 else venc_list[0]]
            u_batch = model.dit_velocity(inp_batch, 1.0, 0.0, venc_batch)
            del inp_list, venc_list, inp_batch, venc_batch
            for idx, (hi, wi) in enumerate(batch_coords):
                he, we = hi + lt_size, wi + lt_size
                u_acc[:, :, hi:he, wi:we] += u_batch[idx:idx + 1] * g_weight
                w_acc[:, :, hi:he, wi:we] += g_weight
            del u_batch
            if pbar is not None:
                pbar.update_absolute(min(pbar.total, pbar.current + len(batch_coords)))

        sr_latent = z - u_acc / w_acc
        del tile_venc, u_acc, w_acc, z, noise, lq_latent, g_weight

    if perf.get("unload_dit_before_decode", True):
        for _p in (model.dit_patcher, model.vision_patcher):
            try:
                comfy.model_management.unload_model_and_clones(_p, unload_additional_models=False)
            except Exception:
                pass
    reclaim_gb = float(perf.get("reclaim_before_decode_gb", 4.0))
    if reclaim_gb > 0:
        keep_vae = [comfy.model_management.LoadedModel(model.vae_patcher)]
        comfy.model_management.free_memory(int(reclaim_gb * (1024 ** 3)), device, keep_loaded=keep_vae)
    comfy.model_management.soft_empty_cache()
    dec_tile, dec_overlap = _adaptive_vae_tile(device, vae_tile_size, vae_tile_overlap, perf)
    decoded_pm1 = model.decode_tiled(sr_latent, latents_mean, latents_std, dec_tile, dec_overlap)
    return decoded_pm1[:, :, :h, :w]


def run_vosr2(
    model,
    images_bhwc01: torch.Tensor,
    upscale: int,
    seed: int,
    color_alignment: str,
    tile_size: int,
    tile_overlap: int,
    vae_tile_size: int,
    vae_tile_overlap: int,
) -> torch.Tensor:
    if images_bhwc01.shape[-1] != 3:
        raise ValueError(f"VOSR2Upscale expects a 3-channel RGB IMAGE, got {images_bhwc01.shape[-1]} channels.")
    if tile_size > 0 and tile_overlap >= tile_size:
        raise ValueError(f"VOSR2Upscale: tile_overlap ({tile_overlap}) must be smaller than tile_size ({tile_size}).")
    if vae_tile_size > 0 and vae_tile_overlap >= vae_tile_size:
        raise ValueError(f"VOSR2Upscale: vae_tile_overlap ({vae_tile_overlap}) must be smaller than vae_tile_size ({vae_tile_size}).")

    device = model.dit_patcher.load_device
    resized01 = _resize_to_target(images_bhwc01, upscale, device)
    b, _, h, w = resized01.shape

    if tile_size == 0 and (h > 512 or w > 512):
        logging.warning(
            f"VOSR2Upscale: target size {w}x{h} (after {upscale}x upscale) exceeds VOSR 2.0's "
            f"native 512px training resolution with tile_size=0 (DiT tiling disabled). VOSR2.md "
            f"states tiling is not optional above 512px -- set tile_size > 0 (e.g. 512) or "
            f"quality will likely degrade."
        )
    if vae_tile_size == 0 and (h > 1024 or w > 1024):
        logging.warning(
            f"VOSR2Upscale: target size {w}x{h} (after {upscale}x upscale) with vae_tile_size=0 "
            f"(VAE tiling disabled) decodes the full image in one pass regardless of tile_size -- "
            f"this is a common source of CUDA out-of-memory errors at this resolution. Set "
            f"vae_tile_size > 0 (e.g. 1024) to bound peak VRAM."
        )

    if tile_size > 0:
        perf = _load_perf_cfg()
        _, _, h, w = resized01.shape
        total_tiles = b * _count_dit_tiles(h, w, tile_size, tile_overlap)
        pbar = comfy.utils.ProgressBar(total_tiles)
        aligned_items = []
        use_gpu_align = (b == 1) and bool(perf.get("gpu_color_align_single_image", True))
        for i in range(b):
            item_pm1 = _run_tiled_single(
                model,
                resized01[i:i + 1],
                seed + i,
                tile_size,
                tile_overlap,
                vae_tile_size,
                vae_tile_overlap,
                pbar=pbar,
                perf=perf,
            )
            item01 = (item_pm1.clamp(-1.0, 1.0) + 1.0) / 2.0
            del item_pm1
            if use_gpu_align:
                aligned_gpu = apply_color_alignment(item01, resized01[i:i + 1], color_alignment)
                aligned_items.append(aligned_gpu.cpu())
                del aligned_gpu, item01
            else:
                aligned_items.append(apply_color_alignment(item01.cpu(), resized01[i:i + 1].cpu(), color_alignment))
                del item01
        aligned01 = torch.cat(aligned_items, dim=0)
        del resized01
        if perf.get("unload_after_run", True):
            for _p in (model.vae_patcher, model.dit_patcher, model.vision_patcher):
                try:
                    comfy.model_management.unload_model_and_clones(_p, unload_additional_models=False)
                except Exception:
                    pass
            comfy.model_management.soft_empty_cache()
    else:
        outputs_pm1 = _run_untiled_batch(model, resized01, seed, vae_tile_size, vae_tile_overlap)
        decoded01 = (outputs_pm1.clamp(-1.0, 1.0) + 1.0) / 2.0
        aligned01 = apply_color_alignment(decoded01, resized01, color_alignment)

    return aligned01.movedim(1, -1)
