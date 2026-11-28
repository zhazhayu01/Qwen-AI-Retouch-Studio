/* ComfyPS Studio - Real Adobe Photoshop UXP Bridge (with graceful browser preview fallback) */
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

  function arrayBufferToBlob(ab, mime) {
    return new Blob([ab], { type: mime || 'image/png' });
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

  function browserPickFiles(accept, multiple) {
    return new Promise((resolve) => {
      const input = document.createElement('input');
      input.type = 'file';
      input.accept = accept || 'image/jpeg,image/png,image/webp,image/tiff';
      input.multiple = Boolean(multiple);
      input.onchange = async () => {
        const files = Array.from(input.files || []);
        const results = [];
        for (const f of files) {
          const buf = await f.arrayBuffer();
          results.push({ name: f.name, buffer: buf, mime: f.type || 'image/jpeg' });
        }
        resolve(results);
      };
      input.click();
    });
  }

  async function extractSelectionMaskDataUrl(docId, docW, docH) {
    if (!ps.imaging || typeof ps.imaging.getSelection !== 'function') return null;
    try {
      const selObj = await ps.imaging.getSelection({ documentID: docId });
      if (!selObj || !selObj.imageData) return null;
      const bounds = selObj.sourceBounds || { left: 0, top: 0, right: docW, bottom: docH };
      const bw = Math.max(1, Math.round(bounds.right - bounds.left));
      const bh = Math.max(1, Math.round(bounds.bottom - bounds.top));
      const raw = await selObj.imageData.getData();
      if (typeof selObj.imageData.dispose === 'function') selObj.imageData.dispose();

      // Build full-canvas proxy mask (capped to 2048 longest side)
      const scale = Math.min(1, 2048 / Math.max(docW, docH));
      const pw = Math.max(1, Math.round(docW * scale));
      const ph = Math.max(1, Math.round(docH * scale));

      const cropCanvas = document.createElement('canvas');
      cropCanvas.width = bw;
      cropCanvas.height = bh;
      const cctx = cropCanvas.getContext('2d');
      const imgData = cctx.createImageData(bw, bh);
      for (let i = 0; i < bw * bh; i++) {
        const v = raw[i] || 0;
        imgData.data[i * 4] = v;
        imgData.data[i * 4 + 1] = v;
        imgData.data[i * 4 + 2] = v;
        imgData.data[i * 4 + 3] = 255;
      }
      cctx.putImageData(imgData, 0, 0);

      const fullCanvas = document.createElement('canvas');
      fullCanvas.width = pw;
      fullCanvas.height = ph;
      const fctx = fullCanvas.getContext('2d');
      fctx.fillStyle = '#000000';
      fctx.fillRect(0, 0, pw, ph);
      fctx.drawImage(
        cropCanvas,
        Math.round(bounds.left * scale),
        Math.round(bounds.top * scale),
        Math.max(1, Math.round(bw * scale)),
        Math.max(1, Math.round(bh * scale))
      );
      return fullCanvas.toDataURL('image/png');
    } catch (_) {
      return null;
    }
  }

  /**
   * Read active Photoshop document into PNG ArrayBuffer (+ optional active PS selection mask).
   */
  async function readActiveDocument(options) {
    const opts = options || {};
    if (!isUXP) {
      const files = await browserPickFiles('image/*', false);
      if (!files.length) return null;
      return {
        name: files[0].name,
        buffer: files[0].buffer,
        mime: files[0].mime,
        selectionMaskDataUrl: null,
        fromPS: false
      };
    }

    const activeDoc = ps.app.activeDocument;
    if (!activeDoc) {
      throw new Error('Photoshop 中未打开任何文档，请先打开客片');
    }

    const docName = activeDoc.title || 'Photoshop_Doc.png';
    const docId = activeDoc.id;
    const docW = activeDoc.width;
    const docH = activeDoc.height;
    const fs = uxp.storage.localFileSystem;
    const formats = uxp.storage.formats;
    const tempFolder = await fs.getTemporaryFolder();
    const outName = 'comfyps_in_' + Date.now() + '.png';
    const tempFile = await tempFolder.createFile(outName, { overwrite: true });

    let selectionMaskDataUrl = null;
    await ps.core.executeAsModal(async () => {
      if (opts.autoSyncSelection) {
        selectionMaskDataUrl = await extractSelectionMaskDataUrl(docId, docW, docH);
      }

      const dup = await activeDoc.duplicate('ComfyPS_Export_Tmp');
      try {
        if (dup.layers && dup.layers.length > 1) {
          await dup.flatten();
        }
        await dup.saveAs.png(tempFile, { compression: 4, interlaced: false }, true);
      } finally {
        await dup.closeWithoutSaving();
      }
    }, { commandName: 'ComfyPS 读取当前文档' });

    const buffer = await tempFile.read({ format: formats.binary });
    try { await tempFile.delete(); } catch (_) {}

    return {
      name: docName,
      buffer,
      mime: 'image/png',
      selectionMaskDataUrl,
      fromPS: true
    };
  }

  /**
   * Place processed full-res PNG back into active Photoshop document as Smart Object or new layer.
   */
  async function writeResultToPS(arrayBuffer, options) {
    const opts = options || {};
    const layerName = opts.layerName || 'ComfyPS · AI 精修';
    const nonDestructive = opts.nonDestructive !== false;

    if (!isUXP) {
      triggerBrowserDownload(arrayBufferToBlob(arrayBuffer, 'image/png'), layerName.replace(/[^\w\u4e00-\u9fa5.-]+/g, '_') + '.png');
      return { mode: 'download' };
    }

    const activeDoc = ps.app.activeDocument;
    if (!activeDoc) {
      throw new Error('Photoshop 中未找到目标文档，无法写入图层');
    }

    const fs = uxp.storage.localFileSystem;
    const formats = uxp.storage.formats;
    const tempFolder = await fs.getTemporaryFolder();
    const file = await tempFolder.createFile('comfyps_out_' + Date.now() + '.png', { overwrite: true });
    await file.write(arrayBuffer, { format: formats.binary });
    const token = fs.createSessionToken(file);

    await ps.core.executeAsModal(async () => {
      await ps.action.batchPlay([
        {
          _obj: 'placeEvent',
          null: { _path: token, _kind: 'local' },
          freeTransformCenterState: { _enum: 'quadCenterState', _value: 'QCSAverage' },
          offset: {
            _obj: 'offset',
            horizontal: { _unit: 'pixelsUnit', _value: 0 },
            vertical: { _unit: 'pixelsUnit', _value: 0 }
          },
          _options: { dialogOptions: 'dontDisplay' }
        }
      ], { synchronousExecution: false, modalBehavior: 'execute' });

      if (!nonDestructive) {
        await ps.action.batchPlay([
          {
            _obj: 'rasterizeLayer',
            _target: [{ _ref: 'layer', _enum: 'ordinal', _value: 'targetEnum' }],
            _options: { dialogOptions: 'dontDisplay' }
          }
        ], { synchronousExecution: false, modalBehavior: 'execute' });
      }

      if (activeDoc.activeLayers && activeDoc.activeLayers[0]) {
        activeDoc.activeLayers[0].name = layerName;
      }
    }, { commandName: 'ComfyPS 写入精修图层' });

    return { mode: nonDestructive ? 'smart_object' : 'raster_layer' };
  }

  /**
   * Save Adobe .cube 3D LUT and create a native Photoshop Color Lookup Adjustment Layer.
   */
  async function applyCubeLutToPS(cubeText, options) {
    const opts = options || {};
    const safeTitle = (opts.title || 'ComfyPS_Grade').replace(/[^\w\u4e00-\u9fa5-]+/g, '_');
    const filename = safeTitle + '.cube';

    if (!isUXP) {
      triggerBrowserDownload(new Blob([cubeText], { type: 'text/plain;charset=utf-8' }), filename);
      return { mode: 'download', filename };
    }

    const activeDoc = ps.app.activeDocument;
    if (!activeDoc) {
      throw new Error('Photoshop 中未打开目标文档，无法创建颜色查找图层');
    }

    const fs = uxp.storage.localFileSystem;
    const dataFolder = await fs.getDataFolder();
    let lutsDir;
    try {
      lutsDir = await dataFolder.getEntry('luts');
    } catch (_) {
      lutsDir = await dataFolder.createFolder('luts');
    }
    const lutFile = await lutsDir.createFile(filename, { overwrite: true });
    await lutFile.write(cubeText);
    const nativePath = lutFile.nativePath;

    await ps.core.executeAsModal(async () => {
      await ps.action.batchPlay([
        {
          _obj: 'make',
          _target: [{ _ref: 'adjustmentLayer' }],
          using: {
            _obj: 'adjustmentLayer',
            name: 'ComfyPS LUT · ' + (opts.sampleName || 'AI 追色'),
            type: {
              _obj: 'colorLookup',
              lookupType: { _enum: 'colorLookupType', _value: '3DLUT' },
              name: nativePath,
              dataOrder: { _enum: 'colorLookupOrder', _value: 'RGB' },
              tableOrder: { _enum: 'colorLookupOrder', _value: 'RGB' }
            }
          },
          _options: { dialogOptions: 'dontDisplay' }
        }
      ], { synchronousExecution: false, modalBehavior: 'execute' });
    }, { commandName: 'ComfyPS 映射颜色查找图层' });

    return { mode: 'color_lookup_layer', path: nativePath };
  }

  /**
   * Pick a folder of client photos (UXP getFolder) or multiple image files.
   */
  async function pickClientPhotos() {
    if (!isUXP) {
      return browserPickFiles('image/*', true);
    }
    const fs = uxp.storage.localFileSystem;
    const formats = uxp.storage.formats;
    const folder = await fs.getFolder();
    if (!folder) return [];
    const entries = await folder.getEntries();
    const out = [];
    for (const entry of entries) {
      if (!entry.isFile) continue;
      const lower = entry.name.toLowerCase();
      if (!/\.(jpe?g|png|webp|tiff?)$/.test(lower)) continue;
      const buffer = await entry.read({ format: formats.binary });
      out.push({
        name: entry.name,
        buffer,
        mime: lower.endsWith('.png') ? 'image/png' : 'image/jpeg'
      });
    }
    return out;
  }

  async function pickSingleSampleImage() {
    if (!isUXP) {
      const files = await browserPickFiles('image/*', false);
      return files[0] || null;
    }
    const fs = uxp.storage.localFileSystem;
    const formats = uxp.storage.formats;
    const file = await fs.getFileForOpening({ types: ['jpg', 'jpeg', 'png', 'webp'] });
    if (!file) return null;
    const buffer = await file.read({ format: formats.binary });
    return {
      name: file.name,
      buffer,
      mime: file.name.toLowerCase().endsWith('.png') ? 'image/png' : 'image/jpeg'
    };
  }

  global.PSBridge = {
    isUXP,
    readActiveDocument,
    writeResultToPS,
    applyCubeLutToPS,
    pickClientPhotos,
    pickSingleSampleImage,
    arrayBufferToBase64,
    arrayBufferToBlob
  };
})(window);
