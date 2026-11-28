/* Qwen AI Retouch Lite - Photoshop UXP v5 Native Bridge (with browser preview fallback) */
(function (global) {
  let ps = null;
  let uxp = null;
  let isUXP = false;

  try {
    if (typeof require === 'function') {
      ps = require('photoshop');
      uxp = require('uxp');
      isUXP = Boolean(ps && ps.app && ps.core && uxp && uxp.storage);
    }
  } catch (_) {
    isUXP = false;
  }

  function logBridge(level, msg, detail) {
    try {
      if (global.LiteAPI && typeof global.LiteAPI.sendLog === 'function') {
        global.LiteAPI.sendLog(level, '[ps-bridge] ' + msg, detail);
      }
    } catch (_) {}
  }

  function toNum(v) {
    if (v === null || v === undefined) return 0;
    if (typeof v === 'number') return isFinite(v) ? v : 0;
    if (typeof v === 'object') {
      if (typeof v._value === 'number') return v._value;
      if (typeof v.value === 'number') return v.value;
    }
    const n = Number(v);
    return isFinite(n) ? n : 0;
  }

  function parseBoundsObj(b) {
    if (!b) return null;
    const left = Math.round(toNum(b.left !== undefined ? b.left : b._left));
    const top = Math.round(toNum(b.top !== undefined ? b.top : b._top));
    const right = Math.round(toNum(b.right !== undefined ? b.right : b._right));
    const bottom = Math.round(toNum(b.bottom !== undefined ? b.bottom : b._bottom));
    const w = Math.max(0, right - left);
    const h = Math.max(0, bottom - top);
    if (w <= 0 || h <= 0) return null;
    return { left, top, right, bottom, w, h };
  }

  async function safeBatchPlay(descriptors, tag) {
    try {
      const res = await ps.action.batchPlay(descriptors, {
        synchronousExecution: false,
        modalBehavior: 'execute'
      });
      if (Array.isArray(res)) {
        for (let i = 0; i < res.length; i++) {
          if (res[i] && (res[i]._obj === 'error' || res[i].message)) {
            logBridge('WARN', (tag || 'batchPlay') + ' returned error', JSON.stringify(res[i]));
          }
        }
      }
      return res;
    } catch (err) {
      logBridge('ERROR', (tag || 'batchPlay') + ' threw', err && err.message ? err.message : String(err));
      throw err;
    }
  }

  async function getSelectionBoundsSafe(doc) {
    // 1. Try UXP DOM doc.selection.bounds
    try {
      if (doc && doc.selection && doc.selection.bounds) {
        const parsed = parseBoundsObj(doc.selection.bounds);
        if (parsed) return parsed;
      }
    } catch (_) {}

    // 2. Fallback: read-only batchPlay get selection property on active document
    try {
      const res = await ps.action.batchPlay([
        {
          _obj: 'get',
          _target: [
            { _property: 'selection' },
            { _ref: 'document', _enum: 'ordinal', _value: 'targetEnum' }
          ],
          _options: { dialogOptions: 'dontDisplay' }
        }
      ], { synchronousExecution: false });
      const sel = res && res[0] && res[0].selection;
      if (sel) {
        const parsed = parseBoundsObj(sel);
        if (parsed) return parsed;
      }
    } catch (_) {}

    return null;
  }

  function arrayBufferToBase64(ab) {
    const bytes = new Uint8Array(ab);
    let binary = '';
    const chunk = 0x8000;
    for (let i = 0; i < bytes.length; i += chunk) {
      binary += String.fromCharCode.apply(null, bytes.subarray(i, i + chunk));
    }
    return btoa(binary);
  }

  function triggerBrowserDownload(blob, filename) {
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = filename;
    document.body.appendChild(a);
    a.click();
    setTimeout(() => {
      URL.revokeObjectURL(url);
      a.remove();
    }, 300);
  }

  function loadHtmlImage(src) {
    return new Promise((resolve, reject) => {
      const img = new Image();
      img.onload = () => resolve(img);
      img.onerror = reject;
      img.src = src;
    });
  }

  function browserPickImageFile() {
    return new Promise((resolve) => {
      const input = document.createElement('input');
      input.type = 'file';
      input.accept = 'image/jpeg,image/png,image/webp,image/tiff';
      input.onchange = async () => {
        const f = input.files && input.files[0];
        if (!f) {
          resolve(null);
          return;
        }
        const buffer = await f.arrayBuffer();
        const dataUrl = 'data:' + (f.type || 'image/png') + ';base64,' + arrayBufferToBase64(buffer);
        let width = 0;
        let height = 0;
        try {
          const img = await loadHtmlImage(dataUrl);
          width = img.naturalWidth || img.width;
          height = img.naturalHeight || img.height;
        } catch (_) {}
        resolve({
          name: f.name,
          buffer,
          mime: f.type || 'image/png',
          dataUrl,
          width,
          height
        });
      };
      input.click();
    });
  }

  /**
   * Fast read of active Photoshop document & selection bounds (no flatten/export).
   */
  async function inspectActiveDocument() {
    if (!isUXP) {
      return null;
    }
    const doc = ps.app.activeDocument;
    if (!doc) {
      return { hasDoc: false };
    }
    const sel = await getSelectionBoundsSafe(doc);
    return {
      hasDoc: true,
      docId: doc.id,
      docTitle: doc.title || 'Photoshop_Doc',
      width: Math.round(toNum(doc.width)),
      height: Math.round(toNum(doc.height)),
      hasSelection: Boolean(sel),
      selW: sel ? sel.w : 0,
      selH: sel ? sel.h : 0,
      bounds: sel ? { left: sel.left, top: sel.top, right: sel.right, bottom: sel.bottom } : null
    };
  }

  // ==================== Zero-Canvas Pure-JS PNG Encoder (UXP has NO HTML5 2D <canvas>!) ====================

  const CRC32_TABLE = (function () {
    const t = new Uint32Array(256);
    for (let n = 0; n < 256; n++) {
      let c = n;
      for (let k = 0; k < 8; k++) {
        c = (c & 1) ? (0xEDB88320 ^ (c >>> 1)) : (c >>> 1);
      }
      t[n] = c >>> 0;
    }
    return t;
  })();

  function crc32(bytes, start, len) {
    let c = 0xFFFFFFFF;
    const end = start + len;
    for (let i = start; i < end; i++) {
      c = CRC32_TABLE[(c ^ bytes[i]) & 0xFF] ^ (c >>> 8);
    }
    return (c ^ 0xFFFFFFFF) >>> 0;
  }

  function adler32(bytes) {
    let a = 1;
    let b = 0;
    for (let i = 0; i < bytes.length; i++) {
      a = (a + bytes[i]) % 65521;
      b = (b + a) % 65521;
    }
    return ((b << 16) | a) >>> 0;
  }

  function writeU32BE(buf, off, val) {
    buf[off] = (val >>> 24) & 0xFF;
    buf[off + 1] = (val >>> 16) & 0xFF;
    buf[off + 2] = (val >>> 8) & 0xFF;
    buf[off + 3] = val & 0xFF;
  }

  function makePngChunk(typeStr, data) {
    const chunk = new Uint8Array(12 + data.length);
    writeU32BE(chunk, 0, data.length);
    for (let i = 0; i < 4; i++) chunk[4 + i] = typeStr.charCodeAt(i);
    chunk.set(data, 8);
    const crc = crc32(chunk, 4, 4 + data.length);
    writeU32BE(chunk, 8 + data.length, crc);
    return chunk;
  }

  /**
   * Encode raw 8-bit RGB (components=3) or Grayscale (components=1) buffer into a valid PNG data URI
   * using stored zlib blocks. Zero HTML5 <canvas>, 100% compatible with Adobe UXP.
   */
  function encodeBufferToPngDataUrl(pixelBuf, width, height, components) {
    const isGray = components === 1;
    const rowBytes = width * (isGray ? 1 : 3);
    const rawLen = height * (1 + rowBytes);
    const rawScan = new Uint8Array(rawLen);
    for (let y = 0; y < height; y++) {
      const dstOff = y * (1 + rowBytes);
      rawScan[dstOff] = 0; // PNG filter type 0 (None)
      rawScan.set(pixelBuf.subarray(y * rowBytes, (y + 1) * rowBytes), dstOff + 1);
    }

    // Wrap rawScan in stored (uncompressed) zlib stream (max 65535 bytes per deflate block)
    const maxBlock = 65535;
    const numBlocks = Math.max(1, Math.ceil(rawLen / maxBlock));
    const zlib = new Uint8Array(2 + rawLen + numBlocks * 5 + 4);
    zlib[0] = 0x78;
    zlib[1] = 0x01;
    let pos = 2;
    let srcOff = 0;
    for (let b = 0; b < numBlocks; b++) {
      const remaining = rawLen - srcOff;
      const len = Math.min(maxBlock, remaining);
      const isLast = (b === numBlocks - 1) ? 1 : 0;
      zlib[pos++] = isLast;
      zlib[pos++] = len & 0xFF;
      zlib[pos++] = (len >>> 8) & 0xFF;
      const nlen = (~len) & 0xFFFF;
      zlib[pos++] = nlen & 0xFF;
      zlib[pos++] = (nlen >>> 8) & 0xFF;
      zlib.set(rawScan.subarray(srcOff, srcOff + len), pos);
      pos += len;
      srcOff += len;
    }
    writeU32BE(zlib, pos, adler32(rawScan));

    const ihdrData = new Uint8Array(13);
    writeU32BE(ihdrData, 0, width);
    writeU32BE(ihdrData, 4, height);
    ihdrData[8] = 8; // bit depth
    ihdrData[9] = isGray ? 0 : 2; // 0 = grayscale, 2 = RGB
    ihdrData[10] = 0;
    ihdrData[11] = 0;
    ihdrData[12] = 0;

    const sig = new Uint8Array([137, 80, 78, 71, 13, 10, 26, 10]);
    const ihdr = makePngChunk('IHDR', ihdrData);
    const idat = makePngChunk('IDAT', zlib);
    const iend = makePngChunk('IEND', new Uint8Array(0));

    const out = new Uint8Array(sig.length + ihdr.length + idat.length + iend.length);
    let o = 0;
    out.set(sig, o); o += sig.length;
    out.set(ihdr, o); o += ihdr.length;
    out.set(idat, o); o += idat.length;
    out.set(iend, o);
    return 'data:image/png;base64,' + arrayBufferToBase64(out.buffer);
  }

  /**
   * Encode RGB Uint8Array (w * h * 3) to a compact JPEG data URI via native UXP `ps.imaging.encodeImageData`,
   * with automatic fallback to our zero-canvas pure-JS PNG encoder.
   */
  async function encodeRgbFastInUXP(rgbBuf, width, height) {
    if (isUXP && ps.imaging && typeof ps.imaging.createImageDataFromBuffer === 'function' && typeof ps.imaging.encodeImageData === 'function') {
      let imgDataObj = null;
      try {
        imgDataObj = await ps.imaging.createImageDataFromBuffer(rgbBuf, {
          width,
          height,
          components: 3,
          chunky: true,
          colorSpace: 'RGB'
        });
        const b64 = await ps.imaging.encodeImageData({
          imageData: imgDataObj,
          base64: true
        });
        if (typeof b64 === 'string' && b64.length > 16) {
          return {
            dataUrl: 'data:image/jpeg;base64,' + b64,
            mime: 'image/jpeg'
          };
        }
      } catch (encErr) {
        logBridge('WARN', 'ps.imaging.encodeImageData fallback to pure-JS PNG', encErr && encErr.message ? encErr.message : String(encErr));
      } finally {
        if (imgDataObj && typeof imgDataObj.dispose === 'function') {
          try { imgDataObj.dispose(); } catch (_) {}
        }
      }
    }
    return {
      dataUrl: encodeBufferToPngDataUrl(rgbBuf, width, height, 3),
      mime: 'image/png'
    };
  }

  async function extractSelectionMaskDataUrl(docId, docW, docH) {
    if (!ps.imaging || typeof ps.imaging.getSelection !== 'function') return null;
    try {
      const selObj = await ps.imaging.getSelection({ documentID: docId });
      if (!selObj || !selObj.imageData) return null;
      const sb = selObj.sourceBounds || { left: 0, top: 0, right: docW, bottom: docH };
      const parsed = parseBoundsObj(sb) || { left: 0, top: 0, right: docW, bottom: docH, w: docW, h: docH };
      const bw = Math.max(1, selObj.imageData.width || parsed.w);
      const bh = Math.max(1, selObj.imageData.height || parsed.h);
      let raw;
      try {
        raw = await selObj.imageData.getData();
      } finally {
        if (typeof selObj.imageData.dispose === 'function') selObj.imageData.dispose();
      }

      // Build full-canvas proxy grayscale mask (capped to 1024px longest side — zero HTML5 <canvas>!)
      const scale = Math.min(1, 1024 / Math.max(docW, docH));
      const pw = Math.max(1, Math.round(docW * scale));
      const ph = Math.max(1, Math.round(docH * scale));
      const dstX0 = Math.max(0, Math.min(pw - 1, Math.round(parsed.left * scale)));
      const dstY0 = Math.max(0, Math.min(ph - 1, Math.round(parsed.top * scale)));
      const dstW = Math.max(1, Math.min(pw - dstX0, Math.round(parsed.w * scale)));
      const dstH = Math.max(1, Math.min(ph - dstY0, Math.round(parsed.h * scale)));

      const fullGray = new Uint8Array(pw * ph);
      for (let dy = 0; dy < dstH; dy++) {
        const sy = Math.min(bh - 1, Math.floor((dy * bh) / dstH));
        const srcRow = sy * bw;
        const dstRow = (dstY0 + dy) * pw + dstX0;
        for (let dx = 0; dx < dstW; dx++) {
          const sx = Math.min(bw - 1, Math.floor((dx * bw) / dstW));
          fullGray[dstRow + dx] = raw[srcRow + sx] || 0;
        }
      }

      const maskDataUrl = encodeBufferToPngDataUrl(fullGray, pw, ph, 1);
      return {
        maskDataUrl,
        bounds: {
          left: parsed.left,
          top: parsed.top,
          right: parsed.right,
          bottom: parsed.bottom
        }
      };
    } catch (err) {
      logBridge('WARN', 'extractSelectionMaskDataUrl failed', err && err.message ? err.message : String(err));
      return null;
    }
  }

  /**
   * Compute GooHAI GH_MaskCropV2 context crop rectangle around PS selection in 1:1 document coordinates.
   */
  function computeContextCropRect(selBounds, docW, docH, contextMultiplier) {
    const mult = Math.max(1.0, Math.min(4.0, Number(contextMultiplier) || 1.4));
    const shortSide = Math.min(selBounds.w, selBounds.h);
    const longSide = Math.max(selBounds.w, selBounds.h);
    const expandBase = shortSide * (mult - 1.0);
    const minMargin = mult <= 1.01 ? 0 : Math.max(longSide * 0.22, 64);

    const padTop = Math.round(Math.max(expandBase * 0.75, minMargin * 0.85));
    const padSide = Math.round(Math.max(expandBase, minMargin));

    const rawX0 = Math.max(0, selBounds.left - padSide);
    const rawY0 = Math.max(0, selBounds.top - padTop);
    const rawX1 = Math.min(docW, selBounds.right + padSide);
    const rawY1 = Math.min(docH, selBounds.bottom + padSide);

    let cw = Math.max(1, Math.min(docW, rawX1 - rawX0));
    let ch = Math.max(1, Math.min(docH, rawY1 - rawY0));

    const minShort = Math.ceil(Math.max(cw, ch) * 0.48);
    if (cw < minShort) cw = Math.min(docW, minShort);
    if (ch < minShort) ch = Math.min(docH, minShort);

    const cx = Math.floor((rawX0 + rawX1) / 2);
    const cy = Math.floor((rawY0 + rawY1) / 2);
    let left = Math.max(0, Math.min(docW - cw, cx - Math.floor(cw / 2)));
    let top = Math.max(0, Math.min(docH - ch, cy - Math.floor(ch / 2)));

    // Guarantee full selection inclusion
    if (left > selBounds.left) left = selBounds.left;
    if (top > selBounds.top) top = selBounds.top;
    if (left + cw < selBounds.right) left = Math.max(0, selBounds.right - cw);
    if (top + ch < selBounds.bottom) top = Math.max(0, selBounds.bottom - ch);

    return { left, top, right: left + cw, bottom: top + ch, width: cw, height: ch };
  }

  /**
   * Read active Photoshop selection raw grayscale pixels + bounds (supports both 8-bit & 16-bit docs).
   */
  async function readSelectionRawInModal(docId, docW, docH) {
    if (!ps.imaging || typeof ps.imaging.getSelection !== 'function') return null;
    try {
      let selObj = null;
      try {
        selObj = await ps.imaging.getSelection({ documentID: docId, componentSize: 8 });
      } catch (_) {
        selObj = await ps.imaging.getSelection({ documentID: docId });
      }
      if (!selObj || !selObj.imageData) return null;

      const sb = selObj.sourceBounds || { left: 0, top: 0, right: docW, bottom: docH };
      const parsed = parseBoundsObj(sb);
      if (!parsed) {
        if (typeof selObj.imageData.dispose === 'function') selObj.imageData.dispose();
        return null;
      }

      const bw = Math.max(1, selObj.imageData.width || parsed.w);
      const bh = Math.max(1, selObj.imageData.height || parsed.h);
      let raw;
      try {
        raw = await selObj.imageData.getData();
      } finally {
        if (typeof selObj.imageData.dispose === 'function') selObj.imageData.dispose();
      }

      let gray8;
      if (raw instanceof Uint16Array) {
        gray8 = new Uint8Array(raw.length);
        for (let i = 0; i < raw.length; i++) {
          gray8[i] = Math.min(255, Math.round((raw[i] * 255) / 32768));
        }
      } else if (raw instanceof Uint8Array) {
        gray8 = raw;
      } else {
        gray8 = new Uint8Array(raw);
      }

      let hasNonZero = false;
      for (let i = 0; i < gray8.length; i++) {
        if (gray8[i] > 8) {
          hasNonZero = true;
          break;
        }
      }
      if (!hasNonZero) return null;

      return { bounds: parsed, bw, bh, gray8 };
    } catch (err) {
      return null;
    }
  }

  /**
   * Zero-flash, 1:1 native pixel capture from Photoshop via `ps.imaging.getPixels`!
   * - NEVER calls `activeDoc.duplicate()` or `saveAs.png()` (completely eliminates tab flash & Home Screen jump!)
   * - When a PS selection exists: reads ONLY the GooHAI context-expanded local crop at 1:1 pixels + exact 1:1 mask!
   * - Preserves the exact PS document `colorProfile` string for zero-ICC-shift `putPixels` write-back!
   */
  async function captureActiveDocument(options) {
    if (!isUXP) {
      return null;
    }
    const opts = options || {};
    const activeDoc = ps.app.activeDocument;
    if (!activeDoc) {
      throw new Error('Photoshop 中未打开任何文档，请先打开图片');
    }
    if (!ps.imaging || typeof ps.imaging.getPixels !== 'function') {
      throw new Error('当前 Photoshop 版本不支持 UXP Imaging API (需要 PS 24.5+)');
    }

    const docId = activeDoc.id;
    const docTitle = activeDoc.title || 'Photoshop_Doc';
    const docW = Math.round(toNum(activeDoc.width));
    const docH = Math.round(toNum(activeDoc.height));
    const maxInferSize = Math.max(768, Math.min(2560, Math.round(Number(opts.maxInferSize) || 1536)));
    const contextMultiplier = Math.max(1.0, Math.min(4.0, Number(opts.contextMultiplier) || 1.4));

    const startedAt = Date.now();
    let selRawInfo = null;
    let cropRect = null;
    let rawPixels = null;
    let readW = 0;
    let readH = 0;
    let actualComps = 4;
    let colorProfile = null;
    let maskDataUrl = null;

    await ps.core.executeAsModal(async () => {
      selRawInfo = await readSelectionRawInModal(docId, docW, docH);

      if (selRawInfo) {
        cropRect = computeContextCropRect(selRawInfo.bounds, docW, docH, contextMultiplier);
      } else {
        cropRect = { left: 0, top: 0, right: docW, bottom: docH, width: docW, height: docH };
      }

      const cropMax = Math.max(cropRect.width, cropRect.height);
      const reqOpts = {
        documentID: docId,
        sourceBounds: {
          left: cropRect.left,
          top: cropRect.top,
          right: cropRect.right,
          bottom: cropRect.bottom
        },
        componentSize: 8,
        colorSpace: 'RGB',
        applyAlpha: false
      };

      // Local selection crops <= maxInferSize are read 1:1 native pixels with ZERO scaling!
      // Only downscale in C++ if crop exceeds maxInferSize (Rust Lanczos3-restores to exact cropW x cropH on write-back).
      if (cropMax > maxInferSize) {
        if (cropRect.width >= cropRect.height) {
          reqOpts.targetSize = { width: maxInferSize };
        } else {
          reqOpts.targetSize = { height: maxInferSize };
        }
      }

      const imgObj = await ps.imaging.getPixels(reqOpts);
      if (!imgObj || !imgObj.imageData) {
        throw new Error('无法读取 Photoshop 文档像素数据');
      }

      try {
        readW = imgObj.imageData.width;
        readH = imgObj.imageData.height;
        colorProfile = imgObj.imageData.colorProfile || null;
        const comps = imgObj.imageData.components || 4;
        const data = await imgObj.imageData.getData({ chunky: true });
        rawPixels = (data instanceof Uint8Array) ? data : new Uint8Array(data);
        const total = readW * readH;
        actualComps = (rawPixels.length === total * 4)
          ? 4
          : ((rawPixels.length === total * 3) ? 3 : comps);
      } finally {
        if (typeof imgObj.imageData.dispose === 'function') {
          imgObj.imageData.dispose();
        }
      }

      // Build exact 1:1 local mask aligned to (readW, readH) inside cropRect
      if (selRawInfo) {
        const sb = selRawInfo.bounds;
        const sx = readW / cropRect.width;
        const sy = readH / cropRect.height;
        const dstX0 = Math.max(0, Math.min(readW - 1, Math.round((sb.left - cropRect.left) * sx)));
        const dstY0 = Math.max(0, Math.min(readH - 1, Math.round((sb.top - cropRect.top) * sy)));
        const dstW = Math.max(1, Math.min(readW - dstX0, Math.round(sb.w * sx)));
        const dstH = Math.max(1, Math.min(readH - dstY0, Math.round(sb.h * sy)));

        const cropMask = new Uint8Array(readW * readH);
        const bw = selRawInfo.bw;
        const bh = selRawInfo.bh;
        const gray8 = selRawInfo.gray8;

        if (dstW === bw && dstH === bh) {
          for (let dy = 0; dy < dstH; dy++) {
            const srcOff = dy * bw;
            const dstOff = (dstY0 + dy) * readW + dstX0;
            cropMask.set(gray8.subarray(srcOff, srcOff + bw), dstOff);
          }
        } else {
          for (let dy = 0; dy < dstH; dy++) {
            const srcY = Math.min(bh - 1, Math.floor((dy * bh) / dstH));
            const srcRow = srcY * bw;
            const dstRow = (dstY0 + dy) * readW + dstX0;
            for (let dx = 0; dx < dstW; dx++) {
              const srcX = Math.min(bw - 1, Math.floor((dx * bw) / dstW));
              cropMask[dstRow + dx] = gray8[srcRow + srcX] || 0;
            }
          }
        }

        maskDataUrl = encodeBufferToPngDataUrl(cropMask, readW, readH, 1);
      }
    }, { commandName: 'Qwen AI 1:1 读取画布' });

    const elapsedMs = Date.now() - startedAt;
    logBridge(
      'INFO',
      'captureActiveDocument(getPixels) ok',
      docTitle + ' doc=' + docW + 'x' + docH
        + ' crop=(' + cropRect.left + ',' + cropRect.top + ' ' + cropRect.width + 'x' + cropRect.height + ')'
        + ' read=' + readW + 'x' + readH + 'x' + actualComps
        + ' profile=' + (colorProfile || 'default')
        + ' sel=' + Boolean(selRawInfo)
        + ' ' + elapsedMs + 'ms'
    );

    return {
      docId,
      docTitle,
      width: docW,
      height: docH,
      rawPixels,
      rawWidth: readW,
      rawHeight: readH,
      rawComponents: actualComps,
      colorProfile,
      cropRect,
      preCropped: Boolean(selRawInfo),
      selectionMaskDataUrl: maskDataUrl,
      selectionBounds: selRawInfo ? selRawInfo.bounds : null,
      fromPS: true,
      elapsedMs
    };
  }

  /**
   * Capture ONLY the currently active layer tightly cropped to its pixel bounds (intersected with
   * active selection if present) via native C++ `ps.imaging.getPixels` (~30ms, zero doc duplicate!).
   */
  async function captureActiveLayerAsRef() {
    if (!isUXP) {
      return browserPickImageFile();
    }
    const activeDoc = ps.app.activeDocument;
    if (!activeDoc) {
      throw new Error('Photoshop 中未打开文档，无法提取当前图层');
    }
    const activeLayer = activeDoc.activeLayers && activeDoc.activeLayers[0];
    if (!activeLayer) {
      throw new Error('请先在 Photoshop 图层面板选中一个参考图层');
    }

    const layerName = activeLayer.name || '当前图层';
    const docW = Math.round(toNum(activeDoc.width));
    const docH = Math.round(toNum(activeDoc.height));

    // Read tight bounding box of ONLY the active layer (clamped to canvas)
    const rawLayerBounds = parseBoundsObj(activeLayer.bounds) || parseBoundsObj(activeLayer.boundsNoEffects);
    let cropBounds = null;
    if (rawLayerBounds) {
      const left = Math.max(0, Math.min(docW, rawLayerBounds.left));
      const top = Math.max(0, Math.min(docH, rawLayerBounds.top));
      const right = Math.max(left, Math.min(docW, rawLayerBounds.right));
      const bottom = Math.max(top, Math.min(docH, rawLayerBounds.bottom));
      if (right - left > 0 && bottom - top > 0) {
        cropBounds = { left, top, right, bottom, w: right - left, h: bottom - top };
      }
    }

    // If user also drew an active selection, intersect with layer bounds (or use selection if layer has no bounds)
    const sel = await getSelectionBoundsSafe(activeDoc);
    if (sel) {
      if (cropBounds) {
        const ix0 = Math.max(cropBounds.left, sel.left);
        const iy0 = Math.max(cropBounds.top, sel.top);
        const ix1 = Math.min(cropBounds.right, sel.right);
        const iy1 = Math.min(cropBounds.bottom, sel.bottom);
        if (ix1 - ix0 > 4 && iy1 - iy0 > 4) {
          cropBounds = { left: ix0, top: iy0, right: ix1, bottom: iy1, w: ix1 - ix0, h: iy1 - iy0 };
        }
      } else {
        cropBounds = sel;
      }
    }

    if (!cropBounds || cropBounds.w <= 0 || cropBounds.h <= 0) {
      throw new Error('当前图层「' + layerName + '」在画布内为空，请选中包含图像的图层');
    }

    // Cap reference image to 1280px longest side directly in C++ for instant transfer
    const maxSide = Math.max(cropBounds.w, cropBounds.h);
    const scale = maxSide > 1280 ? (1280 / maxSide) : 1;
    const targetW = Math.max(1, Math.round(cropBounds.w * scale));
    const targetH = Math.max(1, Math.round(cropBounds.h * scale));

    const startedAt = Date.now();
    let pixelsResult = null;
    let usedCompositeFallback = false;
    let encodedOut = null;

    await ps.core.executeAsModal(async () => {
      if (!ps.imaging || typeof ps.imaging.getPixels !== 'function') {
        throw new Error('当前 Photoshop 版本不支持 UXP Imaging API (需要 PS 24.5+)');
      }

      const reqOpts = {
        documentID: activeDoc.id,
        layerID: activeLayer.id,
        sourceBounds: {
          left: cropBounds.left,
          top: cropBounds.top,
          right: cropBounds.right,
          bottom: cropBounds.bottom
        },
        componentSize: 8,
        colorSpace: 'RGB',
        applyAlpha: false
      };
      // Only pass targetSize when downscaling (single dominant axis avoids aspect rejection in PS)
      if (maxSide > 1280) {
        if (cropBounds.w >= cropBounds.h) {
          reqOpts.targetSize = { width: targetW };
        } else {
          reqOpts.targetSize = { height: targetH };
        }
      }

      let imgObj = null;
      try {
        imgObj = await ps.imaging.getPixels(reqOpts);
      } catch (layerErr) {
        logBridge('WARN', 'getPixels(layerID) failed, falling back to cropped composite', layerErr && layerErr.message ? layerErr.message : String(layerErr));
        usedCompositeFallback = true;
        delete reqOpts.layerID;
        imgObj = await ps.imaging.getPixels(reqOpts);
      }

      if (!imgObj || !imgObj.imageData) {
        throw new Error('无法读取图层「' + layerName + '」像素数据');
      }

      let w, h, comps, raw;
      try {
        w = imgObj.imageData.width;
        h = imgObj.imageData.height;
        comps = imgObj.imageData.components || 4;
        raw = await imgObj.imageData.getData({ chunky: true });
      } finally {
        if (typeof imgObj.imageData.dispose === 'function') {
          imgObj.imageData.dispose();
        }
      }

      const total = w * h;
      const actualComps = (raw.length === total * 4)
        ? 4
        : ((raw.length === total * 3) ? 3 : comps);

      // Auto-trim transparent borders if layer had a layer mask or loose transparent padding
      let x0 = 0, y0 = 0, x1 = w - 1, y1 = h - 1;
      if (actualComps === 4) {
        let minX = w, minY = h, maxX = -1, maxY = -1;
        for (let py = 0; py < h; py++) {
          const rowOff = py * w * 4;
          for (let px = 0; px < w; px++) {
            if (raw[rowOff + px * 4 + 3] > 8) {
              if (px < minX) minX = px;
              if (px > maxX) maxX = px;
              if (py < minY) minY = py;
              if (py > maxY) maxY = py;
            }
          }
        }
        if (maxX < minX || maxY < minY) {
          throw new Error('当前图层「' + layerName + '」完全透明，没有可见像素');
        }
        x0 = minX;
        y0 = minY;
        x1 = maxX;
        y1 = maxY;
      }

      const outW = x1 - x0 + 1;
      const outH = y1 - y0 + 1;
      const rgbBuf = new Uint8Array(outW * outH * 3);

      if (actualComps === 4) {
        // Composite transparent cutout cleanly over pure white (#FFFFFF) for Qwen 2.1 visual encoder
        let di = 0;
        for (let py = y0; py <= y1; py++) {
          const rowOff = py * w * 4;
          for (let px = x0; px <= x1; px++) {
            const si = rowOff + px * 4;
            const aByte = raw[si + 3];
            if (aByte === 255) {
              rgbBuf[di++] = raw[si];
              rgbBuf[di++] = raw[si + 1];
              rgbBuf[di++] = raw[si + 2];
            } else if (aByte === 0) {
              rgbBuf[di++] = 255;
              rgbBuf[di++] = 255;
              rgbBuf[di++] = 255;
            } else {
              const a = aByte / 255;
              const inv = 1 - a;
              rgbBuf[di++] = Math.round(raw[si] * a + 255 * inv);
              rgbBuf[di++] = Math.round(raw[si + 1] * a + 255 * inv);
              rgbBuf[di++] = Math.round(raw[si + 2] * a + 255 * inv);
            }
          }
        }
      } else if (actualComps === 3) {
        let di = 0;
        for (let py = y0; py <= y1; py++) {
          const rowOff = py * w * 3;
          for (let px = x0; px <= x1; px++) {
            const si = rowOff + px * 3;
            rgbBuf[di++] = raw[si];
            rgbBuf[di++] = raw[si + 1];
            rgbBuf[di++] = raw[si + 2];
          }
        }
      } else {
        let di = 0;
        for (let py = y0; py <= y1; py++) {
          const rowOff = py * w;
          for (let px = x0; px <= x1; px++) {
            const v = raw[rowOff + px] || 0;
            rgbBuf[di++] = v;
            rgbBuf[di++] = v;
            rgbBuf[di++] = v;
          }
        }
      }

      // Encode directly via native UXP `ps.imaging.encodeImageData` (JPEG ~5ms) or pure-JS PNG (zero <canvas>!)
      encodedOut = await encodeRgbFastInUXP(rgbBuf, outW, outH);
      pixelsResult = { w: outW, h: outH, comps: actualComps };
    }, { commandName: 'Qwen AI 极速读取当前图层' });

    const elapsedMs = Date.now() - startedAt;

    logBridge(
      'INFO',
      'captureActiveLayerAsRef ok',
      layerName + ' crop=' + cropBounds.w + 'x' + cropBounds.h + ' -> ' + pixelsResult.w + 'x' + pixelsResult.h + ' comps=' + pixelsResult.comps + ' fallback=' + usedCompositeFallback + ' ' + elapsedMs + 'ms'
    );

    return {
      name: (usedCompositeFallback ? '区域 · ' : '图层 · ') + layerName,
      mime: encodedOut.mime,
      dataUrl: encodedOut.dataUrl,
      width: pixelsResult.w,
      height: pixelsResult.h,
      elapsedMs
    };
  }

  /**
   * Pick a local reference image file via UXP file dialog or browser input.
   */
  async function pickReferenceImage() {
    if (!isUXP) {
      return browserPickImageFile();
    }
    const fs = uxp.storage.localFileSystem;
    const formats = uxp.storage.formats;
    const file = await fs.getFileForOpening({ types: ['jpg', 'jpeg', 'png', 'webp'] });
    if (!file) return null;
    const buffer = await file.read({ format: formats.binary });
    const lower = file.name.toLowerCase();
    const mime = lower.endsWith('.png') ? 'image/png' : (lower.endsWith('.webp') ? 'image/webp' : 'image/jpeg');
    const dataUrl = 'data:' + mime + ';base64,' + arrayBufferToBase64(buffer);
    let width = 0;
    let height = 0;
    try {
      const img = await loadHtmlImage(dataUrl);
      width = img.naturalWidth || img.width;
      height = img.naturalHeight || img.height;
    } catch (_) {}
    return {
      name: file.name,
      buffer,
      mime,
      dataUrl,
      width,
      height
    };
  }

  function normalizePsColorProfile(profile) {
    if (!profile || typeof profile !== 'string') return null;
    const p = profile.trim();
    if (!p || p === 'Display' || p === 'Untagged RGB' || p === 'RGB') return null;
    if (p === 'sRGB') return 'sRGB IEC61966-2.1';
    return p;
  }

  async function createImageDataSafe(buf, width, height, components, colorSpace, colorProfile) {
    const baseOpts = {
      width,
      height,
      components,
      chunky: true,
      colorSpace
    };
    const normProfile = colorSpace === 'RGB' ? normalizePsColorProfile(colorProfile) : null;
    if (normProfile) {
      try {
        return await ps.imaging.createImageDataFromBuffer(buf, Object.assign({}, baseOpts, { colorProfile: normProfile }));
      } catch (err) {
        logBridge('WARN', 'createImageDataFromBuffer with colorProfile failed, retrying default', normProfile + ': ' + (err && err.message ? err.message : String(err)));
      }
    }
    return ps.imaging.createImageDataFromBuffer(buf, baseOpts);
  }

  /**
   * Zero-ICC-shift 1:1 native pixel write-back via `ps.imaging.putPixels`!
   * - Creates a clean empty pixel layer in targetDoc (no temp PNG, no placeEvent ICC conversion!)
   * - Default (`autoMask = false`): writes transparent-edge local RGBA patch directly at `(cropX, cropY)` —
   *   1:1 pixel alignment, outside selection is 100% transparent, ZERO fake rectangle mask!
   * - Optional (`autoMask = true`): writes full opaque local RGB patch + exact 1:1 grayscale mask via
   *   `ps.imaging.putLayerMask` (falls back gracefully to transparent RGBA if unsupported).
   */
  async function writeRawPatchToPS(rawPatch, options) {
    const opts = options || {};
    const layerName = opts.layerName || 'Qwen AI · 精修结果';
    const smartObject = Boolean(opts.smartObject);
    const mergeHistory = opts.mergeHistory !== false;
    const autoMask = Boolean(opts.autoMask);
    const hasSelection = Boolean(opts.hasSelection);
    const colorProfile = opts.colorProfile || null;

    if (!isUXP) {
      return { status: 'applied', mode: 'browser' };
    }

    let targetDoc = ps.app.activeDocument;
    if (!targetDoc) {
      return { status: 'doc_mismatch', reason: 'Photoshop 中未打开目标文档' };
    }

    let needSwitchDoc = null;
    if (opts.targetDocId && targetDoc.id !== opts.targetDocId) {
      if (opts.switchToOriginalDoc) {
        const found = Array.from(ps.app.documents || []).find((d) => d.id === opts.targetDocId);
        if (!found) {
          throw new Error('原文档已关闭，请重新打开原文档或先切换到目标文档');
        }
        needSwitchDoc = found;
        targetDoc = found;
      } else {
        return {
          status: 'doc_mismatch',
          reason: '当前活动文档已切换，等待贴回原文档'
        };
      }
    }

    const docW = Math.round(toNum(targetDoc.width));
    const docH = Math.round(toNum(targetDoc.height));
    const crop = opts.cropRect || { left: 0, top: 0, width: docW, height: docH };
    const cropX = Math.max(0, Math.round(crop.left || 0));
    const cropY = Math.max(0, Math.round(crop.top || 0));
    const cropW = Math.max(1, Math.round(crop.width || rawPatch.width));
    const cropH = Math.max(1, Math.round(crop.height || rawPatch.height));

    const pw = rawPatch.width;
    const ph = rawPatch.height;
    const rgba = rawPatch.rgba;

    await ps.core.executeAsModal(async (executionContext) => {
      if (needSwitchDoc) {
        ps.app.activeDocument = needSwitchDoc;
      }
      let suspensionId = null;
      if (mergeHistory && executionContext && executionContext.hostControl) {
        try {
          suspensionId = await executionContext.hostControl.suspendHistory({
            documentID: targetDoc.id,
            name: layerName
          });
        } catch (_) {
          suspensionId = null;
        }
      }

      try {
        // 1. Create clean empty normal pixel layer
        let newLayer = null;
        try {
          if (typeof targetDoc.createLayer === 'function') {
            newLayer = await targetDoc.createLayer({ name: layerName });
          }
        } catch (_) {}

        if (!newLayer) {
          await safeBatchPlay([
            {
              _obj: 'make',
              _target: [{ _ref: 'layer' }],
              using: { _obj: 'layer', name: layerName },
              _options: { dialogOptions: 'dontDisplay' }
            }
          ], 'makeEmptyLayer');
          newLayer = targetDoc.activeLayers && targetDoc.activeLayers[0];
        }

        if (!newLayer || !newLayer.id) {
          throw new Error('创建结果图层失败');
        }

        // 2. Write exact 1:1 pixels via native `ps.imaging.putPixels` (Rust already Lanczos3-resized to cropW x cropH!)
        //    Convert to Smart Object BEFORE attaching any layer mask so the mask stays directly editable on the Smart Object!
        let usedRealLayerMask = false;
        let convertedSmartObject = false;

        async function convertActiveToSmartObject() {
          if (!smartObject || convertedSmartObject) return;
          try {
            await safeBatchPlay([
              {
                _obj: 'newPlacedLayer',
                _options: { dialogOptions: 'dontDisplay' }
              }
            ], 'convertToSmartObject');
            convertedSmartObject = true;
            if (targetDoc.activeLayers && targetDoc.activeLayers[0]) {
              newLayer = targetDoc.activeLayers[0];
            }
          } catch (soErr) {
            logBridge('WARN', 'convertToSmartObject failed', soErr && soErr.message ? soErr.message : String(soErr));
          }
        }

        if (autoMask && hasSelection && typeof ps.imaging.putLayerMask === 'function') {
          // Editable mask mode: write full opaque RGB patch -> optional Smart Object -> exact 1:1 grayscale selection mask
          const total = pw * ph;
          const opaqueRgb = new Uint8Array(total * 3);
          const maskGray = new Uint8Array(total);
          for (let i = 0; i < total; i++) {
            const si = i * 4;
            const di = i * 3;
            opaqueRgb[di] = rgba[si];
            opaqueRgb[di + 1] = rgba[si + 1];
            opaqueRgb[di + 2] = rgba[si + 2];
            maskGray[i] = rgba[si + 3];
          }

          let rgbImgData = null;
          let maskImgData = null;
          try {
            rgbImgData = await createImageDataSafe(opaqueRgb, pw, ph, 3, 'RGB', colorProfile);
            await ps.imaging.putPixels({
              documentID: targetDoc.id,
              layerID: newLayer.id,
              imageData: rgbImgData,
              targetBounds: { left: cropX, top: cropY },
              replace: true
            });

            // Convert to Smart Object BEFORE adding the mask so the mask sits outside the Smart Object
            await convertActiveToSmartObject();

            // Create black hide-all mask, then stamp exact 1:1 feathered selection into it
            await safeBatchPlay([
              {
                _obj: 'make',
                new: { _class: 'channel' },
                at: { _ref: 'channel', _enum: 'channel', _value: 'mask' },
                using: { _enum: 'userMaskEnabled', _value: 'hideAll' },
                _options: { dialogOptions: 'dontDisplay' }
              }
            ], 'makeHideAllMask');

            maskImgData = await createImageDataSafe(maskGray, pw, ph, 1, 'Grayscale', null);
            await ps.imaging.putLayerMask({
              documentID: targetDoc.id,
              layerID: newLayer.id,
              imageData: maskImgData,
              targetBounds: { left: cropX, top: cropY },
              replace: true
            });
            usedRealLayerMask = true;
          } catch (maskErr) {
            logBridge('WARN', 'putLayerMask fallback to transparent RGBA patch', maskErr && maskErr.message ? maskErr.message : String(maskErr));
            try {
              await safeBatchPlay([
                {
                  _obj: 'delete',
                  _target: [{ _ref: 'channel', _enum: 'channel', _value: 'mask' }],
                  _options: { dialogOptions: 'dontDisplay' }
                }
              ], 'deleteFailedMask');
            } catch (_) {}
          } finally {
            if (rgbImgData && typeof rgbImgData.dispose === 'function') rgbImgData.dispose();
            if (maskImgData && typeof maskImgData.dispose === 'function') maskImgData.dispose();
          }
        }

        if (!usedRealLayerMask) {
          // Default 1:1 local patch mode: direct transparent-edge RGBA putPixels (ZERO offset, ZERO mask clutter!)
          let rgbaImgData = null;
          try {
            rgbaImgData = await createImageDataSafe(rgba, pw, ph, 4, 'RGB', colorProfile);
            await ps.imaging.putPixels({
              documentID: targetDoc.id,
              layerID: newLayer.id,
              imageData: rgbaImgData,
              targetBounds: { left: cropX, top: cropY },
              replace: true
            });
          } finally {
            if (rgbaImgData && typeof rgbaImgData.dispose === 'function') rgbaImgData.dispose();
          }

          await convertActiveToSmartObject();

          // For full-frame edit with explicit autoMask checked, attach clean white Reveal-All mask
          if (autoMask && !hasSelection) {
            await safeBatchPlay([
              {
                _obj: 'make',
                new: { _class: 'channel' },
                at: { _ref: 'channel', _enum: 'channel', _value: 'mask' },
                using: { _enum: 'userMaskEnabled', _value: 'revealAll' },
                _options: { dialogOptions: 'dontDisplay' }
              }
            ], 'makeRevealAllMask');
          }
        }

        if (targetDoc.activeLayers && targetDoc.activeLayers[0]) {
          targetDoc.activeLayers[0].name = layerName;
        }
      } finally {
        if (suspensionId !== null && executionContext && executionContext.hostControl) {
          try {
            await executionContext.hostControl.resumeHistory(suspensionId);
          } catch (_) {}
        }
      }
    }, { commandName: layerName });

    logBridge(
      'INFO',
      'writeRawPatchToPS(putPixels) ok',
      layerName + ' pos=(' + cropX + ',' + cropY + ') patch=' + pw + 'x' + ph
        + ' target=' + cropW + 'x' + cropH
        + ' profile=' + (colorProfile || 'default')
        + ' smartObj=' + smartObject
        + ' autoMask=' + autoMask
    );

    return {
      status: 'applied',
      mode: smartObject ? 'smart_object' : 'pixel_patch_1to1'
    };
  }

  /**
   * Browser download fallback / legacy PNG placement helper.
   */
  async function writeResultToPS(arrayBuffer, options) {
    const opts = options || {};
    const layerName = opts.layerName || 'Qwen AI · 精修结果';
    if (!isUXP) {
      if (opts.downloadOnBrowser) {
        const safeName = layerName.replace(/[^\w\u4e00-\u9fa5.-]+/g, '_') + '.png';
        triggerBrowserDownload(new Blob([arrayBuffer], { type: 'image/png' }), safeName);
      }
      return { status: 'applied', mode: 'browser' };
    }
    throw new Error('请升级后台并走 1:1 原始像素通道 writeRawPatchToPS');
  }

  /**
   * Capture active PS document resized to `maxSide` (default 1024px) as raw 8-bit RGB/RGBA
   * with ZERO temp files and 16-bit/wide-gamut safety (`componentSize: 8`, sRGB).
   */
  async function captureForSeg(options) {
    const opts = options || {};
    const maxSide = Math.max(256, Math.min(2048, Number(opts.maxSide) || 1024));
    const preferJpeg = Boolean(opts.preferJpeg);

    if (!isUXP) {
      // Browser preview fallback: pick a local file and return encoded bytes
      const file = opts.browserFile || await browserPickImageFile();
      if (!file) return null;
      const buf = await file.arrayBuffer();
      return {
        docId: 'browser_' + file.name,
        docName: file.name,
        origW: 0,
        origH: 0,
        width: 0,
        height: 0,
        pixelFormat: (file.type && file.type.includes('png')) ? 'png' : 'jpeg',
        pixelEpoch: String(file.size) + '_' + String(file.lastModified || 0),
        bytes: new Uint8Array(buf),
        browserFile: file
      };
    }

    const activeDoc = ps.app.activeDocument;
    if (!activeDoc) {
      throw new Error('Photoshop 中未打开任何文档');
    }
    if (!ps.imaging || typeof ps.imaging.getPixels !== 'function') {
      throw new Error('当前 Photoshop 版本不支持 UXP Imaging API (需要 PS 24.5+)');
    }

    const docId = String(activeDoc.id);
    const docName = activeDoc.title || 'Photoshop_Doc';
    const origW = Math.max(1, Math.round(toNum(activeDoc.width)));
    const origH = Math.max(1, Math.round(toNum(activeDoc.height)));
    const scale = Math.min(1, maxSide / Math.max(origW, origH));
    const targetW = Math.max(1, Math.round(origW * scale));
    const targetH = Math.max(1, Math.round(origH * scale));

    let activeLayerId = 0;
    try {
      if (activeDoc.activeLayers && activeDoc.activeLayers[0]) {
        activeLayerId = activeDoc.activeLayers[0].id || 0;
      }
    } catch (_) {}
    let histLen = 0;
    try {
      if (activeDoc.historyStates) histLen = activeDoc.historyStates.length || 0;
    } catch (_) {}
    const pixelEpoch = origW + 'x' + origH + '_l' + activeLayerId + '_h' + histLen;

    let result = null;
    await ps.core.executeAsModal(async () => {
      const imgObj = await ps.imaging.getPixels({
        documentID: activeDoc.id,
        targetSize: { width: targetW, height: targetH },
        componentSize: 8,
        applyAlpha: false
      });
      if (!imgObj || !imgObj.imageData) {
        throw new Error('getPixels 未返回有效像素数据');
      }
      const imgData = imgObj.imageData;
      try {
        const w = imgData.width || targetW;
        const h = imgData.height || targetH;
        const comps = imgData.components || 4;
        if (preferJpeg && typeof ps.imaging.encodeImageData === 'function') {
          try {
            const b64 = await ps.imaging.encodeImageData({
              imageData: imgData,
              base64: true,
              format: 'jpeg',
              quality: 88
            });
            const binStr = atob(b64);
            const jpgBytes = new Uint8Array(binStr.length);
            for (let i = 0; i < binStr.length; i++) jpgBytes[i] = binStr.charCodeAt(i);
            result = {
              docId,
              docName,
              origW,
              origH,
              width: w,
              height: h,
              pixelFormat: 'jpeg',
              pixelEpoch,
              bytes: jpgBytes
            };
            return;
          } catch (_) {
            // Fall through to raw pixel path
          }
        }

        const raw = await imgData.getData();
        const rawBytes = raw instanceof Uint8Array
          ? raw
          : new Uint8Array(raw.buffer, raw.byteOffset || 0, raw.byteLength);

        let pixelFormat = 'rgba8';
        let outBytes = rawBytes;
        if (comps === 3 && rawBytes.length === w * h * 3) {
          pixelFormat = 'rgb8';
        } else if (comps === 4 && rawBytes.length === w * h * 4) {
          // Strip alpha channel to save 25% bandwidth
          const rgb = new Uint8Array(w * h * 3);
          for (let i = 0, j = 0; i < rawBytes.length; i += 4, j += 3) {
            rgb[j] = rawBytes[i];
            rgb[j + 1] = rawBytes[i + 1];
            rgb[j + 2] = rawBytes[i + 2];
          }
          pixelFormat = 'rgb8';
          outBytes = rgb;
        } else if (comps === 1 && rawBytes.length === w * h) {
          const rgb = new Uint8Array(w * h * 3);
          for (let i = 0, j = 0; i < rawBytes.length; i++, j += 3) {
            const v = rawBytes[i];
            rgb[j] = v;
            rgb[j + 1] = v;
            rgb[j + 2] = v;
          }
          pixelFormat = 'rgb8';
          outBytes = rgb;
        }

        result = {
          docId,
          docName,
          origW,
          origH,
          width: w,
          height: h,
          pixelFormat,
          pixelEpoch,
          bytes: outBytes
        };
      } finally {
        if (typeof imgData.dispose === 'function') imgData.dispose();
      }
    }, { commandName: '智能选区预计算采样' });

    return result;
  }

  /**
   * Compute tight non-zero bounding box of a 1-channel grayscale mask and extract a fresh
   * zero-offset Uint8Array crop. Dramatically reduces PS memory pressure on 45MP+ canvases
   * and prevents PS 28 stack overflows (`0xc00000fd`) in `putSelection` / `putLayerMask`.
   */
  function cropMaskToTightBounds(maskBytes, w, h) {
    let minX = w, minY = h, maxX = -1, maxY = -1;
    for (let y = 0; y < h; y++) {
      const rowOff = y * w;
      for (let x = 0; x < w; x++) {
        if (maskBytes[rowOff + x] > 1) {
          if (x < minX) minX = x;
          if (x > maxX) maxX = x;
          if (y < minY) minY = y;
          if (y > maxY) maxY = y;
        }
      }
    }
    if (maxX < minX || maxY < minY) {
      return null;
    }
    const bw = maxX - minX + 1;
    const bh = maxY - minY + 1;
    // Always allocate a brand-new zero-offset Uint8Array
    const cropped = new Uint8Array(bw * bh);
    for (let row = 0; row < bh; row++) {
      const srcStart = (minY + row) * w + minX;
      cropped.set(maskBytes.subarray(srcStart, srcStart + bw), row * bw);
    }
    return { left: minX, top: minY, width: bw, height: bh, bytes: cropped };
  }

  /**
   * Apply a 1:1 8-bit grayscale mask (`maskW x maskH`) back to Photoshop with 1-step Ctrl+Z history.
   * Uses proven `createImageDataSafe(..., 1, 'Grayscale', null)` + tight `targetBounds` crop.
   * action: 'selection' | 'mask' | 'cutout' | 'curves'
   */
  async function applySegMask(maskBytes, maskW, maskH, options) {
    const opts = options || {};
    const action = opts.action || 'selection';
    const labelName = opts.labelName || '智能选区';

    if (!isUXP) {
      logBridge('INFO', 'applySegMask browser preview noop', action + ' ' + maskW + 'x' + maskH);
      return { status: 'browser_preview', action };
    }

    const activeDoc = ps.app.activeDocument;
    if (!activeDoc) {
      throw new Error('Photoshop 中未打开任何文档');
    }
    if (!ps.imaging || typeof ps.imaging.createImageDataFromBuffer !== 'function') {
      throw new Error('当前 Photoshop 版本不支持 UXP Imaging API');
    }

    const tight = cropMaskToTightBounds(maskBytes, maskW, maskH);
    if (!tight) {
      throw new Error('当前语义蒙版为空（未检测到目标区域），请更换关键词或点选位置');
    }

    const cmdTitle = '智能选区 · ' + labelName;
    await ps.core.executeAsModal(async (executionContext) => {
      let suspensionId = null;
      if (executionContext && executionContext.hostControl && typeof executionContext.hostControl.suspendHistory === 'function') {
        try {
          suspensionId = await executionContext.hostControl.suspendHistory({
            documentID: activeDoc.id,
            name: cmdTitle
          });
        } catch (_) {}
      }

      let maskImgData = null;
      try {
        // Use exact proven helper (chunky: true, no invalid Gray Gamma profile, zero byteOffset!)
        maskImgData = await createImageDataSafe(tight.bytes, tight.width, tight.height, 1, 'Grayscale', null);
        const bounds = { left: tight.left, top: tight.top };

        if (action === 'selection') {
          await ps.imaging.putSelection({
            documentID: activeDoc.id,
            imageData: maskImgData,
            targetBounds: bounds,
            replace: true
          });
        } else if (action === 'mask') {
          let targetLayer = activeDoc.activeLayers && activeDoc.activeLayers[0];
          if (!targetLayer) {
            throw new Error('未选中任何图层');
          }
          if (targetLayer.isBackgroundLayer) {
            await safeBatchPlay([
              {
                _obj: 'set',
                _target: [{ _ref: 'layer', _property: 'background' }],
                to: { _obj: 'layer', opacity: { _unit: 'percentUnit', _value: 100 } },
                _options: { dialogOptions: 'dontDisplay' }
              }
            ], 'unlockBgForMask');
            targetLayer = activeDoc.activeLayers && activeDoc.activeLayers[0];
          }
          // Ensure a clean black hideAll mask exists first (proven pattern from writeRawPatchToPS)
          try {
            await safeBatchPlay([
              {
                _obj: 'delete',
                _target: [{ _ref: 'channel', _enum: 'channel', _value: 'mask' }],
                _options: { dialogOptions: 'dontDisplay' }
              }
            ], 'clearOldMask');
          } catch (_) {}
          await safeBatchPlay([
            {
              _obj: 'make',
              new: { _class: 'channel' },
              at: { _ref: 'channel', _enum: 'channel', _value: 'mask' },
              using: { _enum: 'userMaskEnabled', _value: 'hideAll' },
              _options: { dialogOptions: 'dontDisplay' }
            }
          ], 'makeHideAllMaskForSeg');
          await ps.imaging.putLayerMask({
            documentID: activeDoc.id,
            layerID: targetLayer.id,
            imageData: maskImgData,
            targetBounds: bounds,
            replace: true
          });
        } else if (action === 'cutout') {
          await safeBatchPlay([
            {
              _obj: 'duplicate',
              _target: [{ _ref: 'layer', _enum: 'ordinal', _value: 'targetEnum' }],
              name: '智能抠图 · ' + labelName,
              _options: { dialogOptions: 'dontDisplay' }
            }
          ], 'dupLayerForCutout');
          const newLayer = activeDoc.activeLayers && activeDoc.activeLayers[0];
          if (!newLayer) throw new Error('复制图层失败');
          await safeBatchPlay([
            {
              _obj: 'make',
              new: { _class: 'channel' },
              at: { _ref: 'channel', _enum: 'channel', _value: 'mask' },
              using: { _enum: 'userMaskEnabled', _value: 'hideAll' },
              _options: { dialogOptions: 'dontDisplay' }
            }
          ], 'makeHideAllMaskCutout');
          await ps.imaging.putLayerMask({
            documentID: activeDoc.id,
            layerID: newLayer.id,
            imageData: maskImgData,
            targetBounds: bounds,
            replace: true
          });
        } else if (action === 'curves') {
          await safeBatchPlay([
            {
              _obj: 'make',
              _target: [{ _ref: 'adjustmentLayer' }],
              using: {
                _obj: 'adjustmentLayer',
                name: '曲线 · ' + labelName,
                type: {
                  _obj: 'curves',
                  presetKind: { _enum: 'presetKindType', _value: 'presetKindDefault' }
                }
              },
              _options: { dialogOptions: 'dontDisplay' }
            }
          ], 'makeCurvesLayer');
          const adjLayer = activeDoc.activeLayers && activeDoc.activeLayers[0];
          if (!adjLayer) throw new Error('创建曲线调整层失败');
          // Replace default white mask on new adjustment layer with black hideAll before stamping tight bbox
          try {
            await safeBatchPlay([
              {
                _obj: 'delete',
                _target: [{ _ref: 'channel', _enum: 'channel', _value: 'mask' }],
                _options: { dialogOptions: 'dontDisplay' }
              }
            ], 'delDefaultAdjMask');
          } catch (_) {}
          await safeBatchPlay([
            {
              _obj: 'make',
              new: { _class: 'channel' },
              at: { _ref: 'channel', _enum: 'channel', _value: 'mask' },
              using: { _enum: 'userMaskEnabled', _value: 'hideAll' },
              _options: { dialogOptions: 'dontDisplay' }
            }
          ], 'makeHideAllMaskCurves');
          await ps.imaging.putLayerMask({
            documentID: activeDoc.id,
            layerID: adjLayer.id,
            imageData: maskImgData,
            targetBounds: bounds,
            replace: true
          });
        }
      } finally {
        if (maskImgData && typeof maskImgData.dispose === 'function') {
          maskImgData.dispose();
        }
        if (suspensionId !== null && executionContext && executionContext.hostControl) {
          try {
            await executionContext.hostControl.resumeHistory(suspensionId);
          } catch (_) {}
        }
      }
    }, { commandName: cmdTitle });

    logBridge(
      'INFO',
      'applySegMask ok',
      action + ' bbox=(' + tight.left + ',' + tight.top + ' ' + tight.width + 'x' + tight.height + ') / ' + maskW + 'x' + maskH
    );

    return { status: 'applied', action, width: tight.width, height: tight.height };
  }

  global.PSLiteBridge = {
    isUXP,
    inspectActiveDocument,
    captureActiveDocument,
    captureActiveLayerAsRef,
    captureForSeg,
    applySegMask,
    pickReferenceImage,
    browserPickImageFile,
    writeRawPatchToPS,
    writeResultToPS,
    arrayBufferToBase64
  };
})(window);
