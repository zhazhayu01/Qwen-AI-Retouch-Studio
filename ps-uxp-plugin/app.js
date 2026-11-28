/* ComfyPS Studio - Main UXP Application Controller */
(function () {
  'use strict';

  const API = window.ComfyAPI;
  const PS = window.PSBridge;
  const Icons = window.ComfyIcons;

  const SHORTCUT_META = [
    { key: 'brush', label: '画笔增补选区', def: 'B' },
    { key: 'erase', label: '按住 ⌥ Option 减选 / 擦除', def: '⌥ / E' },
    { key: 'brush_size', label: '缩小 / 放大画笔笔刷', def: '[ / ]' },
    { key: 'rect', label: '矩形选框', def: 'M' },
    { key: 'lasso', label: '套索选区', def: 'L' },
    { key: 'wand', label: '智能魔棒 (SAM 点选)', def: 'W' },
    { key: 'rmbg', label: 'RMBG 一键提取主体', def: 'R' },
    { key: 'undo_redo', label: '撤销 / 重做', def: '⌘Z / ⇧⌘Z' },
    { key: 'compare', label: '分屏对比开关', def: '\\' },
    { key: 'enqueue', label: '加入后台队列', def: 'Return' },
    { key: 'prev_next', label: '上一张 / 下一张客片', def: '← / →' },
    { key: 'grid', label: '展开 / 收起客片网格', def: 'G' },
    { key: 'mark_done', label: '手动标为已完成', def: 'K' }
  ];

  // ==================== Global App State ====================
  const state = {
    view: 'workbench', // 'workbench' | 'sample-pool' | 'settings'
    settings: null,
    pipelines: [],
    samples: [],
    sampleCounts: {},
    selectedSample: null, // Active reference sample for AI color grading & PiP
    poolSelectedSample: null,
    poolCategory: 'all',
    poolScene: '',
    poolSearch: '',
    drawerSampleFilter: 'all',

    photos: [], // [{ id, sessionId, name, width, height, proxyWidth, proxyHeight, proxyUrl, originalUrl, status, progress, undoCount, redoCount, colorPreviewUrl, activeColorAlgo, algosDone: {qwen, lut3d, tone}, predictions, predictReason }]
    currentPhotoIdx: -1,
    gridFilter: 'all',
    gridDrawerOpen: true,

    activeTab: 'panel-remove',
    currentTool: 'wand', // 'wand' | 'brush' | 'eraser' | 'lasso' | 'rect' | 'ellipse' | 'pan'
    brushRepairMode: 'add',
    maskPreviewMode: 'red', // 'red' | 'alpha'
    maskMode: 'manual', // 'portrait' | 'bg' | 'skin' | 'manual'
    baseAutoMaskDataUrl: null, // Unrefined base auto mask for live slider refinement

    compareActive: false,
    compareMode: 'original', // 'original' | 'sample'

    queueTasks: [],
    queueCounts: { running: 0, queued: 0, done: 0, failed: 0 },
    activeImmediateJobId: null,

    // Canvas mask & viewport
    maskUndoStack: [],
    maskRedoStack: [],
    zoom: 1.0,
    panX: 0,
    panY: 0,

    // Pending sample upload modal file
    pendingSampleFile: null,
    listeningShortcutBtn: null
  };

  // ==================== DOM Helpers ====================
  const $ = (id) => document.getElementById(id);
  const $$ = (sel) => Array.from(document.querySelectorAll(sel));

  let toastTimer = null;
  function showToast(msg) {
    const box = state.view === 'sample-pool'
      ? $('pool-toast')
      : state.view === 'settings'
        ? $('settings-toast')
        : $('status-toast');
    const txt = state.view === 'sample-pool'
      ? $('pool-toast-text')
      : state.view === 'settings'
        ? $('settings-toast-text')
        : $('status-toast-text');
    if (!box || !txt) return;
    txt.textContent = msg;
    box.classList.remove('hidden');
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => box.classList.add('hidden'), 2800);
  }

  function currentPhoto() {
    if (state.currentPhotoIdx < 0 || state.currentPhotoIdx >= state.photos.length) return null;
    return state.photos[state.currentPhotoIdx];
  }

  function switchView(viewName) {
    state.view = viewName;
    $('view-workbench').classList.toggle('hidden', viewName !== 'workbench');
    $('view-sample-pool').classList.toggle('hidden', viewName !== 'sample-pool');
    $('view-settings').classList.toggle('hidden', viewName !== 'settings');
    if (viewName === 'sample-pool') {
      loadSamples().then(() => renderSamplePoolView());
    } else if (viewName === 'settings') {
      loadSettingsViewData();
    }
  }

  // ==================== Mask Canvas Engine (Offscreen Alpha Buffer + Visual Overlay) ====================
  const maskCanvas = $('mask-canvas');
  const maskCtx = maskCanvas.getContext('2d');
  // Offscreen pure grayscale alpha buffer (white = selected, transparent = unselected)
  const alphaCanvas = document.createElement('canvas');
  alphaCanvas.width = 800;
  alphaCanvas.height = 600;
  const alphaCtx = alphaCanvas.getContext('2d');

  let drawing = false;
  let startPt = null;
  let lastPt = null;
  let lassoPoints = [];
  let panStart = null;

  function resizeMaskBuffers(w, h) {
    const pw = Math.max(16, w || 800);
    const ph = Math.max(16, h || 600);
    maskCanvas.width = pw;
    maskCanvas.height = ph;
    alphaCanvas.width = pw;
    alphaCanvas.height = ph;
    alphaCtx.clearRect(0, 0, pw, ph);
    state.maskUndoStack = [];
    state.maskRedoStack = [];
    state.baseAutoMaskDataUrl = null;
    renderMaskOverlay();
  }

  function snapshotMaskForUndo() {
    try {
      const snap = alphaCtx.getImageData(0, 0, alphaCanvas.width, alphaCanvas.height);
      state.maskUndoStack.push(snap);
      if (state.maskUndoStack.length > 25) state.maskUndoStack.shift();
      state.maskRedoStack = [];
    } catch (_) {}
  }

  function hasMaskPixels() {
    const data = alphaCtx.getImageData(0, 0, alphaCanvas.width, alphaCanvas.height).data;
    for (let i = 3; i < data.length; i += 16) {
      if (data[i] > 16) return true;
    }
    return false;
  }

  function renderMaskOverlay(previewShape) {
    const w = maskCanvas.width;
    const h = maskCanvas.height;
    maskCtx.clearRect(0, 0, w, h);

    if (state.maskPreviewMode === 'alpha') {
      maskCanvas.classList.add('alpha-preview');
      maskCtx.fillStyle = '#000000';
      maskCtx.fillRect(0, 0, w, h);
      maskCtx.drawImage(alphaCanvas, 0, 0);
    } else {
      maskCanvas.classList.remove('alpha-preview');
      // Tint alphaCanvas to Stitch mask rose #F43F5E
      maskCtx.save();
      maskCtx.drawImage(alphaCanvas, 0, 0);
      maskCtx.globalCompositeOperation = 'source-in';
      maskCtx.fillStyle = '#F43F5E';
      maskCtx.fillRect(0, 0, w, h);
      maskCtx.restore();
    }

    // Optional live rubberband preview for rect/ellipse/lasso
    if (previewShape) {
      maskCtx.save();
      maskCtx.strokeStyle = '#B4C5FF';
      maskCtx.fillStyle = 'rgba(244, 63, 94, 0.35)';
      maskCtx.lineWidth = Math.max(1.5, w / 420);
      if (previewShape.type === 'rect') {
        const x = Math.min(previewShape.x0, previewShape.x1);
        const y = Math.min(previewShape.y0, previewShape.y1);
        const rw = Math.abs(previewShape.x1 - previewShape.x0);
        const rh = Math.abs(previewShape.y1 - previewShape.y0);
        maskCtx.fillRect(x, y, rw, rh);
        maskCtx.strokeRect(x, y, rw, rh);
      } else if (previewShape.type === 'ellipse') {
        const cx = (previewShape.x0 + previewShape.x1) / 2;
        const cy = (previewShape.y0 + previewShape.y1) / 2;
        const rx = Math.abs(previewShape.x1 - previewShape.x0) / 2;
        const ry = Math.abs(previewShape.y1 - previewShape.y0) / 2;
        maskCtx.beginPath();
        maskCtx.ellipse(cx, cy, Math.max(1, rx), Math.max(1, ry), 0, 0, Math.PI * 2);
        maskCtx.fill();
        maskCtx.stroke();
      } else if (previewShape.type === 'lasso' && previewShape.points.length > 1) {
        maskCtx.beginPath();
        maskCtx.moveTo(previewShape.points[0].x, previewShape.points[0].y);
        for (let i = 1; i < previewShape.points.length; i++) {
          maskCtx.lineTo(previewShape.points[i].x, previewShape.points[i].y);
        }
        maskCtx.stroke();
      }
      maskCtx.restore();
    }
  }

  /** Export pure white-on-black grayscale PNG DataURL for Rust backend */
  function exportMaskPngDataUrl() {
    const out = document.createElement('canvas');
    out.width = alphaCanvas.width;
    out.height = alphaCanvas.height;
    const octx = out.getContext('2d');
    octx.fillStyle = '#000000';
    octx.fillRect(0, 0, out.width, out.height);
    octx.drawImage(alphaCanvas, 0, 0);
    return out.toDataURL('image/png');
  }

  /** Load grayscale mask PNG (white=selected, black=unselected) into alphaCanvas */
  function loadGrayscaleMaskDataUrl(dataUrl, mergeMode) {
    return new Promise((resolve, reject) => {
      const img = new Image();
      img.onload = () => {
        const w = alphaCanvas.width;
        const h = alphaCanvas.height;
        const tmp = document.createElement('canvas');
        tmp.width = w;
        tmp.height = h;
        const tctx = tmp.getContext('2d');
        tctx.drawImage(img, 0, 0, w, h);
        const src = tctx.getImageData(0, 0, w, h);
        const dst = mergeMode === 'add'
          ? alphaCtx.getImageData(0, 0, w, h)
          : alphaCtx.createImageData(w, h);

        for (let i = 0; i < src.data.length; i += 4) {
          const lum = src.data[i]; // grayscale mask luminance
          if (mergeMode === 'add') {
            const nextA = Math.max(dst.data[i + 3], lum);
            dst.data[i] = 255;
            dst.data[i + 1] = 255;
            dst.data[i + 2] = 255;
            dst.data[i + 3] = nextA;
          } else {
            dst.data[i] = 255;
            dst.data[i + 1] = 255;
            dst.data[i + 2] = 255;
            dst.data[i + 3] = lum;
          }
        }
        alphaCtx.putImageData(dst, 0, 0);
        renderMaskOverlay();
        resolve();
      };
      img.onerror = () => reject(new Error('遮罩图像加载失败'));
      img.src = dataUrl;
    });
  }

  function invertMaskBuffer() {
    snapshotMaskForUndo();
    const w = alphaCanvas.width;
    const h = alphaCanvas.height;
    const imgData = alphaCtx.getImageData(0, 0, w, h);
    for (let i = 0; i < imgData.data.length; i += 4) {
      imgData.data[i] = 255;
      imgData.data[i + 1] = 255;
      imgData.data[i + 2] = 255;
      imgData.data[i + 3] = 255 - imgData.data[i + 3];
    }
    alphaCtx.putImageData(imgData, 0, 0);
    renderMaskOverlay();
    persistActiveMaskDebounced();
  }

  function clearMaskBuffer() {
    snapshotMaskForUndo();
    alphaCtx.clearRect(0, 0, alphaCanvas.width, alphaCanvas.height);
    state.baseAutoMaskDataUrl = null;
    renderMaskOverlay();
    persistActiveMaskDebounced();
  }

  let saveMaskTimer = null;
  function persistActiveMaskDebounced() {
    const photo = currentPhoto();
    if (!photo) return;
    clearTimeout(saveMaskTimer);
    saveMaskTimer = setTimeout(() => {
      if (!photo.sessionId) return;
      API.saveSessionMask(photo.sessionId, exportMaskPngDataUrl()).catch(() => {});
    }, 450);
  }

  function getCanvasPos(e) {
    const rect = maskCanvas.getBoundingClientRect();
    return {
      x: ((e.clientX - rect.left) / Math.max(1, rect.width)) * maskCanvas.width,
      y: ((e.clientY - rect.top) / Math.max(1, rect.height)) * maskCanvas.height
    };
  }

  function paintBrushSegment(p0, p1, erase) {
    const radius = Math.max(3, Number($('brush-size-slider').value) * (maskCanvas.width / 800) * 0.5);
    alphaCtx.save();
    alphaCtx.globalCompositeOperation = erase ? 'destination-out' : 'source-over';
    alphaCtx.strokeStyle = '#FFFFFF';
    alphaCtx.fillStyle = '#FFFFFF';
    alphaCtx.lineWidth = radius * 2;
    alphaCtx.lineCap = 'round';
    alphaCtx.lineJoin = 'round';
    alphaCtx.beginPath();
    alphaCtx.moveTo(p0.x, p0.y);
    alphaCtx.lineTo(p1.x, p1.y);
    alphaCtx.stroke();
    alphaCtx.beginPath();
    alphaCtx.arc(p1.x, p1.y, radius, 0, Math.PI * 2);
    alphaCtx.fill();
    alphaCtx.restore();
  }

  function applyViewportTransform() {
    const box = $('canvas-stage-box');
    box.style.transform = 'translate(' + state.panX + 'px, ' + state.panY + 'px) scale(' + state.zoom + ')';
  }

  maskCanvas.addEventListener('mousedown', async (e) => {
    const photo = currentPhoto();
    if (!photo) return;
    if (state.gridDrawerOpen) setGridDrawerOpen(false);

    if (state.currentTool === 'pan' || e.button === 1) {
      panStart = { x: e.clientX - state.panX, y: e.clientY - state.panY };
      return;
    }

    const pt = getCanvasPos(e);
    if (state.currentTool === 'wand') {
      // SAM3 AI Point-Select Expansion!
      showToast('SAM 智能点选计算中...');
      try {
        const res = await API.samClick(photo.sessionId, pt.x, pt.y);
        snapshotMaskForUndo();
        await loadGrayscaleMaskDataUrl(res.mask_base64, e.altKey ? 'replace' : 'add');
        state.baseAutoMaskDataUrl = exportMaskPngDataUrl();
        persistActiveMaskDebounced();
        showToast('AI 点选扩充完成 (' + res.elapsed_ms + 'ms)');
      } catch (err) {
        showToast('魔棒点选失败：' + err.message);
      }
      return;
    }

    drawing = true;
    startPt = pt;
    lastPt = pt;
    snapshotMaskForUndo();

    if (state.currentTool === 'brush' || state.currentTool === 'eraser') {
      const erase = state.currentTool === 'eraser' || state.brushRepairMode === 'erase' || e.altKey;
      paintBrushSegment(pt, pt, erase);
      renderMaskOverlay();
    } else if (state.currentTool === 'lasso') {
      lassoPoints = [pt];
      renderMaskOverlay({ type: 'lasso', points: lassoPoints });
    }
  });

  window.addEventListener('mousemove', (e) => {
    if (panStart) {
      state.panX = e.clientX - panStart.x;
      state.panY = e.clientY - panStart.y;
      applyViewportTransform();
      return;
    }
    if (!drawing || !startPt) return;
    const pt = getCanvasPos(e);
    if (state.currentTool === 'brush' || state.currentTool === 'eraser') {
      const erase = state.currentTool === 'eraser' || state.brushRepairMode === 'erase' || e.altKey;
      paintBrushSegment(lastPt || pt, pt, erase);
      lastPt = pt;
      renderMaskOverlay();
    } else if (state.currentTool === 'lasso') {
      lassoPoints.push(pt);
      renderMaskOverlay({ type: 'lasso', points: lassoPoints });
    } else if (state.currentTool === 'rect') {
      renderMaskOverlay({ type: 'rect', x0: startPt.x, y0: startPt.y, x1: pt.x, y1: pt.y });
    } else if (state.currentTool === 'ellipse') {
      renderMaskOverlay({ type: 'ellipse', x0: startPt.x, y0: startPt.y, x1: pt.x, y1: pt.y });
    }
  });

  window.addEventListener('mouseup', (e) => {
    if (panStart) {
      panStart = null;
      return;
    }
    if (!drawing || !startPt) return;
    const endPt = getCanvasPos(e);
    const erase = e.altKey || state.brushRepairMode === 'erase';

    alphaCtx.save();
    alphaCtx.globalCompositeOperation = erase ? 'destination-out' : 'source-over';
    alphaCtx.fillStyle = '#FFFFFF';
    if (state.currentTool === 'rect') {
      alphaCtx.fillRect(
        Math.min(startPt.x, endPt.x),
        Math.min(startPt.y, endPt.y),
        Math.abs(endPt.x - startPt.x),
        Math.abs(endPt.y - startPt.y)
      );
    } else if (state.currentTool === 'ellipse') {
      alphaCtx.beginPath();
      alphaCtx.ellipse(
        (startPt.x + endPt.x) / 2,
        (startPt.y + endPt.y) / 2,
        Math.max(1, Math.abs(endPt.x - startPt.x) / 2),
        Math.max(1, Math.abs(endPt.y - startPt.y) / 2),
        0, 0, Math.PI * 2
      );
      alphaCtx.fill();
    } else if (state.currentTool === 'lasso' && lassoPoints.length > 2) {
      alphaCtx.beginPath();
      alphaCtx.moveTo(lassoPoints[0].x, lassoPoints[0].y);
      for (let i = 1; i < lassoPoints.length; i++) {
        alphaCtx.lineTo(lassoPoints[i].x, lassoPoints[i].y);
      }
      alphaCtx.closePath();
      alphaCtx.fill();
    }
    alphaCtx.restore();

    drawing = false;
    startPt = null;
    lastPt = null;
    lassoPoints = [];
    state.baseAutoMaskDataUrl = null;
    renderMaskOverlay();
    persistActiveMaskDebounced();
  });

  $('canvas-stage-viewport').addEventListener('wheel', (e) => {
    if (!currentPhoto()) return;
    e.preventDefault();
    const factor = e.deltaY < 0 ? 1.1 : 0.91;
    state.zoom = Math.min(4.0, Math.max(0.5, state.zoom * factor));
    if (Math.abs(state.zoom - 1.0) < 0.06) {
      state.zoom = 1.0;
      state.panX = 0;
      state.panY = 0;
    }
    applyViewportTransform();
  }, { passive: false });

  // ==================== Photo Upload, PS Read & Group Switcher ====================
  async function ingestPhotoBuffer(buffer, name, mime, selectionMaskDataUrl) {
    const blob = PS.arrayBufferToBlob(buffer, mime || 'image/jpeg');
    const uploaded = await API.uploadImage(blob, name);
    const photo = {
      id: uploaded.session_id,
      sessionId: uploaded.session_id,
      name: name || 'Photo.png',
      width: uploaded.width,
      height: uploaded.height,
      proxyWidth: uploaded.proxy_width,
      proxyHeight: uploaded.proxy_height,
      proxyUrl: API.proxyUrl(uploaded.session_id),
      originalUrl: API.originalUrl(uploaded.session_id),
      status: 'pending',
      progress: 0,
      undoCount: uploaded.undo_count || 0,
      redoCount: uploaded.redo_count || 0,
      colorPreviewUrl: null,
      activeColorAlgo: null,
      algosDone: { qwen: false, lut3d: false, tone: false },
      predictions: [],
      predictReason: ''
    };
    state.photos.push(photo);
    const idx = state.photos.length - 1;
    await selectPhotoByIndex(idx);

    if (selectionMaskDataUrl) {
      await loadGrayscaleMaskDataUrl(selectionMaskDataUrl, 'replace');
      setMountedMaskLabel('#1 PS 选区同步');
      persistActiveMaskDebounced();
    }

    // Trigger real AI Sample Prediction if enabled in settings
    if (!state.settings || state.settings.sample_predict.auto_predict_on_import) {
      runSamplePrediction(photo);
    }
    return photo;
  }

  async function runSamplePrediction(photo) {
    if (!photo || !photo.sessionId) return;
    try {
      const res = await API.predictSamples(photo.sessionId);
      photo.predictions = res.recommendations || [];
      photo.predictReason = res.reason || '';
      if (currentPhoto() && currentPhoto().sessionId === photo.sessionId) {
        renderSmartRecommendations(photo);
        if (photo.predictions.length > 0) {
          const top = photo.predictions[0];
          const found = state.samples.find((s) => s.id === top.id) || {
            id: top.id,
            title: top.title,
            stage: top.stage,
            image_url: top.image_url
          };
          applyReferenceSample(found, top.score + '%');
        }
      }
    } catch (_) {}
  }

  async function selectPhotoByIndex(idx) {
    if (!state.photos.length) return;
    const total = state.photos.length;
    state.currentPhotoIdx = ((idx % total) + total) % total;
    const photo = state.photos[state.currentPhotoIdx];

    $('empty-canvas-prompt').classList.add('hidden');
    const mainImg = $('main-canvas-img');
    mainImg.classList.remove('hidden');
    maskCanvas.classList.remove('hidden');
    state.zoom = 1.0;
    state.panX = 0;
    state.panY = 0;
    applyViewportTransform();

    mainImg.src = photo.colorPreviewUrl || photo.proxyUrl;
    $('canvas-file-name').textContent = photo.name;
    $('canvas-dim-badge').textContent = photo.width + '×' + photo.height;
    $('group-counter').textContent = (state.currentPhotoIdx + 1) + ' / ' + total;
    $('collapsed-photo-name').textContent = photo.name;
    $('collapsed-photo-idx').textContent = (state.currentPhotoIdx + 1) + ' / ' + total;
    $('batch-color-group-label').textContent = '整组追色 (' + total + ')';

    resizeMaskBuffers(photo.proxyWidth, photo.proxyHeight);
    try {
      const saved = await API.getSessionMask(photo.sessionId);
      if (saved && saved.has_mask && saved.mask_base64) {
        await loadGrayscaleMaskDataUrl(saved.mask_base64, 'replace');
      }
    } catch (_) {}

    renderFilmstripGrid();
    renderAlgoRowsForPhoto(photo);
    renderSmartRecommendations(photo);
    syncCompareSource();
  }

  function renderFilmstripGrid() {
    const list = $('filmstrip-grid-list');
    const total = state.photos.length;
    $('filmstrip-grid-title').textContent = '客片网格选片 (' + total + ')';
    $('grid-count-label').textContent = '网格 (' + total + ')';
    $('batch-color-group-label').textContent = '整组追色 (' + total + ')';

    list.innerHTML = '';
    if (!total) {
      list.innerHTML = '<div class="t-label-sm c-outline" style="grid-column: 1 / -1; padding: 8px 0;">暂无客片，点击「读取 PS」或「导入」载入客片组</div>';
      return;
    }

    state.photos.forEach((p, idx) => {
      if (state.gridFilter !== 'all' && p.status !== state.gridFilter) return;
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'filmstrip-grid-item' + (idx === state.currentPhotoIdx ? ' active' : '');

      let statusText = '待修';
      let statusCls = 'c-outline';
      if (p.status === 'processing') {
        statusText = Math.round((p.progress || 0.1) * 100) + '%';
        statusCls = 'c-warning t-mono-sm';
      } else if (p.status === 'queued') {
        statusText = '排队中';
        statusCls = 'c-variant';
      } else if (p.status === 'done') {
        statusText = '已完成';
        statusCls = 'c-success';
      }

      btn.innerHTML =
        '<div class="flex items-center gap-xs min-w-0">' +
          '<img class="filmstrip-thumb" src="' + p.proxyUrl + '" alt="">' +
          '<span class="t-mono-sm c-surface truncate">' + escapeHtml(p.name) + '</span>' +
        '</div>' +
        '<span class="t-label-sm shrink-0 ' + statusCls + '">' + statusText + '</span>';

      btn.addEventListener('click', () => selectPhotoByIndex(idx));
      list.appendChild(btn);
    });
  }

  function setGridDrawerOpen(open) {
    state.gridDrawerOpen = open;
    $('filmstrip-grid-drawer').classList.toggle('hidden', !open);
    $('toggle-grid-drawer-btn').classList.toggle('active', open);
    $('toggle-grid-drawer-btn').classList.toggle('bordered', !open);
  }

  // ==================== Samples & AI Recommendations ====================
  async function loadSamples() {
    try {
      const res = await API.listSamples({
        category: state.poolCategory,
        scene: state.poolScene,
        q: state.poolSearch
      });
      state.samples = res.samples || [];
      state.sampleCounts = res.counts || {};
      if (!state.selectedSample && state.samples.length > 0) {
        applyReferenceSample(state.samples[0], null);
      }
      renderColorTabQuickSamples();
      renderSampleDrawerList();
      if (state.view === 'sample-pool') renderSamplePoolView();
    } catch (_) {}
  }

  function applyReferenceSample(sample, scoreText) {
    if (!sample) return;
    state.selectedSample = sample;
    const imgUrl = API.fullUrl(sample.image_url);
    $('pip-ref-img').src = imgUrl;
    $('pip-ref-title').textContent = sample.title;
    $('pip-ref-stage').textContent = sample.category === 'new' ? '本季新片参考' : (sample.stage || '常规参考');
    if (scoreText) $('pip-match-score').textContent = scoreText;
    $('ref-pip-box').classList.remove('hidden');

    // Reset color algo statuses for active photo when sample changes
    const photo = currentPhoto();
    if (photo) {
      photo.algosDone = { qwen: false, lut3d: false, tone: false };
      renderAlgoRowsForPhoto(photo);
    }

    renderColorTabQuickSamples();
    syncCompareSource();
  }

  function renderSmartRecommendations(photo) {
    const container = $('smart-rec-list');
    const reasonEl = $('ai-predict-reason');
    container.innerHTML = '';

    const recs = (photo && photo.predictions && photo.predictions.length)
      ? photo.predictions
      : state.samples.slice(0, 3).map((s) => ({
          id: s.id,
          title: s.title,
          stage: s.stage,
          category: s.category,
          score: null,
          image_url: s.image_url
        }));

    reasonEl.textContent = photo && photo.predictReason ? ('· ' + photo.predictReason) : '';

    recs.forEach((rec) => {
      const active = state.selectedSample && state.selectedSample.id === rec.id;
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'smart-rec-btn' + (active ? ' active' : '');
      btn.innerHTML =
        '<img class="smart-rec-thumb" src="' + API.fullUrl(rec.image_url) + '" alt="">' +
        '<span class="t-label-sm">' + escapeHtml(rec.title) + '</span>' +
        (rec.score != null ? '<span class="t-mono-sm ' + (active ? 'c-primary' : 'c-outline') + '">' + rec.score + '%</span>' : '');
      btn.addEventListener('click', () => {
        const full = state.samples.find((s) => s.id === rec.id) || rec;
        applyReferenceSample(full, rec.score != null ? rec.score + '%' : null);
        renderSmartRecommendations(photo);
        showToast('已切换参考样片：' + rec.title);
      });
      container.appendChild(btn);
    });
  }

  function renderColorTabQuickSamples() {
    const box = $('color-tab-sample-cards');
    box.innerHTML = '';
    state.samples.slice(0, 2).forEach((s) => {
      const active = state.selectedSample && state.selectedSample.id === s.id;
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'ref-pick-card' + (active ? ' active' : '');
      const prefix = s.category === 'new' ? '新片 · ' : '常规 · ';
      btn.innerHTML =
        '<img src="' + API.fullUrl(s.image_url) + '" alt="">' +
        '<span class="t-label-sm truncate ' + (s.category === 'new' ? 'c-tertiary' : 'c-surface') + '">' +
          escapeHtml(prefix + s.title) +
        '</span>';
      btn.addEventListener('click', () => {
        applyReferenceSample(s, null);
        showToast('已切换参考样片：' + s.title);
      });
      box.appendChild(btn);
    });
  }

  function renderSampleDrawerList() {
    const list = $('sample-drawer-list');
    list.innerHTML = '';
    const filtered = state.samples.filter((s) => state.drawerSampleFilter === 'all' || s.category === state.drawerSampleFilter);
    filtered.forEach((s) => {
      const active = state.selectedSample && state.selectedSample.id === s.id;
      const card = document.createElement('article');
      card.className = 'queue-card' + (active ? ' running' : '');
      card.style.flexDirection = 'row';
      card.style.alignItems = 'center';
      card.style.gap = '10px';
      card.style.padding = '8px';
      card.innerHTML =
        '<img src="' + API.fullUrl(s.image_url) + '" style="width:60px;height:60px;object-fit:cover;border-radius:4px;flex-shrink:0;" alt="">' +
        '<div class="flex-1 min-w-0 flex flex-col gap-xs">' +
          '<div class="flex items-center justify-between gap-xs">' +
            '<span class="t-label-sm ' + (s.category === 'new' ? 'c-tertiary' : 'c-variant') + '">' + escapeHtml(s.stage) + '</span>' +
            '<span class="t-mono-sm c-outline">' + s.usage_count + '次</span>' +
          '</div>' +
          '<span class="t-title-sm c-surface truncate">' + escapeHtml(s.title) + '</span>' +
          '<div class="flex items-center gap-xs">' +
            '<button type="button" class="drawer-pick-btn btn-chip ' + (active ? 'active' : 'bordered') + '">设为参考</button>' +
            '<button type="button" class="drawer-pin-btn btn-chip">' + (s.pinned ? '已置顶' : '置顶') + '</button>' +
          '</div>' +
        '</div>';
      card.querySelector('.drawer-pick-btn').addEventListener('click', () => {
        applyReferenceSample(s, null);
        renderSampleDrawerList();
        showToast('已设为参考样片：' + s.title);
      });
      card.querySelector('.drawer-pin-btn').addEventListener('click', async () => {
        try {
          await API.updateSample(s.id, { pinned: !s.pinned });
          await loadSamples();
          showToast(s.pinned ? '已取消置顶' : '已置顶至推荐首位');
        } catch (err) {
          showToast('更新失败：' + err.message);
        }
      });
      list.appendChild(card);
    });
  }

  // ==================== Full Sample Pool View ====================
  function renderSamplePoolView() {
    const c = state.sampleCounts || {};
    $('cat-count-all').textContent = c.all ?? state.samples.length;
    $('cat-count-regular').textContent = c.regular ?? 0;
    $('cat-count-archive').textContent = c.archive ?? 0;
    $('cat-count-fav').textContent = c.fav ?? 0;
    $('cat-count-draft').textContent = c.draft ?? 0;
    $('pool-total-sync-label').textContent = '已同步 ' + (c.total ?? state.samples.length) + ' 张官方样片';

    const grid = $('pool-sample-grid');
    grid.innerHTML = '';

    if (!state.samples.length) {
      grid.innerHTML = '<div class="t-body-md c-outline" style="grid-column: 1/-1; padding: 24px;">该分类下暂无样片，点击右上角「上传样片」或「同步公司新片」导入</div>';
    }

    if (!state.poolSelectedSample || !state.samples.some((s) => s.id === state.poolSelectedSample.id)) {
      state.poolSelectedSample = state.samples[0] || null;
    }

    state.samples.forEach((s) => {
      const selected = state.poolSelectedSample && state.poolSelectedSample.id === s.id;
      const card = document.createElement('article');
      card.className = 'pool-card' + (selected ? ' selected' : '');
      card.innerHTML =
        '<div class="pool-card-img-wrap">' +
          '<img class="pool-card-img" src="' + API.fullUrl(s.image_url) + '" alt="">' +
          '<span class="pool-card-badge ' + (s.category === 'new' ? 'new' : 'regular') + '">' +
            (s.category === 'new' ? '本季新片' : (s.category === 'draft' ? '本地参考' : '常规品')) +
          '</span>' +
        '</div>' +
        '<div class="flex items-center justify-between" style="padding: 0 4px;">' +
          '<div class="flex flex-col min-w-0">' +
            '<h3 class="t-title-sm c-surface truncate">' + escapeHtml(s.title) + '</h3>' +
            '<span class="t-label-sm c-outline truncate">' + escapeHtml(s.scene) + ' · 使用 ' + s.usage_count + ' 次</span>' +
          '</div>' +
          '<span class="' + (s.pinned ? 'c-primary' : 'c-outline') + '">' + Icons.iconSvg(s.pinned ? 'star' : 'star_outline', 16) + '</span>' +
        '</div>';
      card.addEventListener('click', () => {
        state.poolSelectedSample = s;
        renderSamplePoolView();
      });
      grid.appendChild(card);
    });

    // Update right detail pane
    const sel = state.poolSelectedSample;
    const photo = currentPhoto();
    if (sel) {
      $('detail-title').textContent = sel.title;
      $('detail-stage').textContent = sel.stage;
      $('detail-img').src = API.fullUrl(sel.image_url);
      $('detail-note').textContent = sel.note;
      $('pin-fav-btn').textContent = sel.pinned ? '取消置顶' : '置顶常用';
      $('promote-btn').disabled = sel.category === 'regular';
    }
    if (photo) {
      $('detail-client-img').src = photo.colorPreviewUrl || photo.proxyUrl;
      $('detail-client-name').textContent = photo.name;
    } else {
      $('detail-client-img').removeAttribute('src');
      $('detail-client-name').textContent = '未载入客片';
    }
  }

  // ==================== Shared Mask Modes & Soft-Alpha Refinement ====================
  function setMountedMaskLabel(label) {
    $('shared-mask-tag').textContent = label;
    $('mounted-mask-text').textContent = label;
  }

  async function runQuickMaskMode(mode, label) {
    const photo = currentPhoto();
    setMountedMaskLabel(label);
    state.maskMode = mode;

    $$('.rmbg-quick-btn').forEach((b) => {
      const act = b.dataset.maskMode === mode;
      b.classList.toggle('active', act);
      b.classList.toggle('bordered', !act);
    });

    if (mode === 'manual') {
      selectTool('brush');
      showToast('已切换至手涂遮罩模式');
      return;
    }

    if (!photo) {
      showToast('请先读取 PS 文档或导入客片');
      return;
    }

    const edgeExpand = Number($('edge-expand-slider').value);
    const alphaTighten = Number($('alpha-tighten-slider').value);
    const featherPx = Number($('feather-slider').value);
    const materialHint = $('material-note-input').value.trim();

    if (mode === 'skin') {
      showToast('正在提取人物皮肤遮罩...');
      try {
        const res = await API.skinMask(photo.sessionId);
        snapshotMaskForUndo();
        state.baseAutoMaskDataUrl = res.mask_base64;
        await loadGrayscaleMaskDataUrl(res.mask_base64, 'replace');
        persistActiveMaskDebounced();
        showToast('皮肤遮罩提取完成 (' + res.elapsed_ms + 'ms)');
      } catch (err) {
        showToast('皮肤提取失败：' + err.message);
      }
      return;
    }

    // portrait or bg -> RMBG 2.0/3.0 matting
    showToast(mode === 'bg' ? 'RMBG 正在分离背景区域...' : 'RMBG 正在提取人像主体...');
    try {
      const res = await API.fgMask({
        session_id: photo.sessionId,
        matting_model: 'RMBG-2.0',
        material_hint: materialHint || undefined,
        edge_expand_px: edgeExpand,
        alpha_tighten: alphaTighten,
        feather_px: featherPx,
        invert: mode === 'bg'
      });
      snapshotMaskForUndo();
      state.baseAutoMaskDataUrl = res.mask_base64;
      await loadGrayscaleMaskDataUrl(res.mask_base64, 'replace');
      persistActiveMaskDebounced();
      showToast('已挂载选区：' + label + ' (' + res.elapsed_ms + 'ms)');
    } catch (err) {
      showToast('RMBG 抠图失败：' + err.message);
    }
  }

  let refineTimer = null;
  function scheduleMaskRefine() {
    if (!state.baseAutoMaskDataUrl) return;
    clearTimeout(refineTimer);
    refineTimer = setTimeout(async () => {
      try {
        const res = await API.refineMask({
          mask_base64: state.baseAutoMaskDataUrl,
          edge_expand_px: Number($('edge-expand-slider').value),
          alpha_tighten: Number($('alpha-tighten-slider').value),
          feather_px: Number($('feather-slider').value),
          invert: false
        });
        await loadGrayscaleMaskDataUrl(res.mask_base64, 'replace');
        persistActiveMaskDebounced();
      } catch (_) {}
    }, 220);
  }

  // ==================== AI Remove / Local Edit (Immediate + Queue) ====================
  function buildMaskJobSpec(taskType) {
    const photo = currentPhoto();
    if (!photo) throw new Error('请先读取 PS 文档或导入客片');
    if (!hasMaskPixels()) throw new Error('请先涂抹或提取需要处理的遮罩区域');
    const prompt = taskType === 'local_edit'
      ? $('edit-prompt-input').value.trim()
      : $('remove-prompt-input').value.trim();

    return {
      session_id: photo.sessionId,
      photo_name: photo.name,
      task_type: taskType,
      mask_base64: exportMaskPngDataUrl(),
      prompt,
      feather_px: Number($('feather-slider').value) || 5
    };
  }

  async function enqueueMaskTask(taskType) {
    try {
      const spec = buildMaskJobSpec(taskType);
      const photo = currentPhoto();
      await API.enqueueTask(spec);
      photo.status = 'queued';
      renderFilmstripGrid();
      await refreshQueue();
      showToast('已加入 Rust 后台队列，可继续涂抹下一张');
    } catch (err) {
      showToast(err.message);
    }
  }

  async function runImmediateMaskTask(taskType) {
    let spec;
    try {
      spec = buildMaskJobSpec(taskType);
    } catch (err) {
      showToast(err.message);
      return;
    }

    const photo = currentPhoto();
    const progBox = $('immediate-progress-box');
    const progLabel = $('immediate-progress-label');
    const progPct = $('immediate-progress-pct');
    const progFill = $('immediate-progress-fill');

    progBox.classList.remove('hidden');
    progLabel.textContent = '提交推理任务...';
    progPct.textContent = '5%';
    progFill.style.width = '5%';
    photo.status = 'processing';
    photo.progress = 0.05;
    renderFilmstripGrid();

    try {
      const { job_id } = await API.submitErase(spec);
      state.activeImmediateJobId = job_id;

      const poll = async () => {
        if (state.activeImmediateJobId !== job_id) return;
        const st = await API.pollJob(job_id);
        if (st.status === 'queued' || st.status === 'running') {
          const pct = Math.max(8, Math.round((st.progress || 0.15) * 100));
          progLabel.textContent = st.step && st.total_steps
            ? ('Qwen-Image 2.1 第 ' + st.step + '/' + st.total_steps + ' 步')
            : 'ComfyUI 推理中...';
          progPct.textContent = pct + '%';
          progFill.style.width = pct + '%';
          photo.progress = pct / 100;
          renderFilmstripGrid();
          setTimeout(poll, 450);
        } else if (st.status === 'completed') {
          state.activeImmediateJobId = null;
          progBox.classList.add('hidden');
          photo.status = 'done';
          photo.progress = 1;
          photo.colorPreviewUrl = null;
          photo.proxyUrl = API.proxyUrl(photo.sessionId);
          if (currentPhoto() && currentPhoto().sessionId === photo.sessionId) {
            $('main-canvas-img').src = photo.proxyUrl;
            clearMaskBuffer();
            syncCompareSource();
          }
          renderFilmstripGrid();
          const ms = st.telemetry && st.telemetry.elapsed_ms ? (' (' + (st.telemetry.elapsed_ms / 1000).toFixed(1) + 's)') : '';
          showToast('精修完成并已压入撤销栈' + ms);
        } else if (st.status === 'cancelled') {
          state.activeImmediateJobId = null;
          progBox.classList.add('hidden');
          photo.status = 'pending';
          renderFilmstripGrid();
          showToast('已取消当前生成任务');
        } else {
          state.activeImmediateJobId = null;
          progBox.classList.add('hidden');
          photo.status = 'pending';
          renderFilmstripGrid();
          showToast('生成失败：' + (st.error || '未知错误'));
        }
      };
      setTimeout(poll, 350);
    } catch (err) {
      state.activeImmediateJobId = null;
      progBox.classList.add('hidden');
      photo.status = 'pending';
      renderFilmstripGrid();
      showToast('提交失败：' + err.message);
    }
  }

  // ==================== AI Color Grading (3 Real Backends + Real-Time Preview) ====================
  function renderAlgoRowsForPhoto(photo) {
    const label = $('color-algo-label');
    $$('.algo-row').forEach((row) => {
      const algo = row.dataset.algo;
      const done = Boolean(photo && photo.algosDone && photo.algosDone[algo]);
      const active = Boolean(photo && photo.activeColorAlgo === algo && done);

      row.dataset.status = done ? 'done' : 'idle';
      row.classList.toggle('active', active);

      const dot = row.querySelector('.algo-dot');
      const statusEl = row.querySelector('.algo-status');
      const calcBtn = row.querySelector('.algo-calc-btn');
      const retryBtn = row.querySelector('.algo-retry-btn');

      dot.className = 'algo-dot dot ' + (done ? 'success' : 'outline');
      statusEl.textContent = done ? '已计算' : '未计算';
      statusEl.className = 'algo-status t-mono-sm ' + (done ? 'c-success' : 'c-outline');
      calcBtn.classList.toggle('hidden', done);
      retryBtn.classList.toggle('hidden', !done);
    });

    if (photo && photo.activeColorAlgo && photo.algosDone[photo.activeColorAlgo]) {
      const names = { qwen: 'Qwen 2.1', lut3d: '3D LUT', tone: '影调对齐' };
      label.textContent = names[photo.activeColorAlgo] || photo.activeColorAlgo;
    } else {
      label.textContent = '未计算';
    }
  }

  async function computeColorAlgo(algo, row, isRetry) {
    const photo = currentPhoto();
    if (!photo) {
      showToast('请先读取 PS 文档或导入客片');
      return;
    }
    if (!state.selectedSample) {
      showToast('请先选择一张参考样片');
      return;
    }

    const dot = row.querySelector('.algo-dot');
    const statusEl = row.querySelector('.algo-status');
    const calcBtn = row.querySelector('.algo-calc-btn');
    const retryBtn = row.querySelector('.algo-retry-btn');

    row.dataset.status = 'computing';
    dot.className = 'algo-dot dot warning';
    statusEl.textContent = isRetry ? '重试中...' : '计算中...';
    statusEl.className = 'algo-status t-mono-sm c-warning';
    calcBtn.classList.add('hidden');
    retryBtn.classList.add('hidden');

    try {
      if (algo === 'lut3d') {
        const res = await API.distillRef(photo.sessionId, state.selectedSample.id);
        photo.algosDone.lut3d = true;
        photo.activeColorAlgo = 'lut3d';
        await refreshColorPreview(photo);
        renderAlgoRowsForPhoto(photo);
        showToast('已完成 3D LUT 追色蒸馏 (' + (res.color_grade ? res.color_grade.distill_ms + 'ms' : 'OK') + ')');
      } else if (algo === 'tone') {
        const skinProt = Number($('skin-protect-slider').value) / 100;
        const res = await API.distillMing(photo.sessionId, state.selectedSample.id, {
          skin_protection: skinProt,
          auto_brightness: true,
          auto_contrast: true,
          auto_saturation: true,
          auto_tone: true
        });
        photo.algosDone.tone = true;
        photo.activeColorAlgo = 'tone';
        await refreshColorPreview(photo);
        renderAlgoRowsForPhoto(photo);
        showToast('已完成影调对齐仿色 (' + (res.color_grade ? res.color_grade.distill_ms + 'ms' : 'OK') + ')');
      } else {
        // qwen semantic color grade via ComfyUI
        const { job_id } = await API.submitErase({
          session_id: photo.sessionId,
          task_type: 'color_grade',
          sample_id: state.selectedSample.id,
          mode: 'fast'
        });
        // Poll until complete
        let finished = false;
        while (!finished) {
          await new Promise((r) => setTimeout(r, 500));
          const st = await API.pollJob(job_id);
          if (st.status === 'running') {
            statusEl.textContent = Math.round((st.progress || 0.2) * 100) + '%';
          } else if (st.status === 'completed') {
            finished = true;
          } else if (st.status === 'failed' || st.status === 'cancelled') {
            throw new Error(st.error || '语义追色被中断');
          }
        }
        photo.algosDone.qwen = true;
        photo.activeColorAlgo = 'qwen';
        await refreshColorPreview(photo);
        renderAlgoRowsForPhoto(photo);
        showToast('已完成 Qwen 2.1 语义追色与 LUT 蒸馏');
      }
    } catch (err) {
      renderAlgoRowsForPhoto(photo);
      showToast('追色计算失败：' + err.message);
    }
  }

  let colorPreviewTimer = null;
  function scheduleColorPreview() {
    const photo = currentPhoto();
    if (!photo || !photo.activeColorAlgo || !photo.algosDone[photo.activeColorAlgo]) return;
    clearTimeout(colorPreviewTimer);
    colorPreviewTimer = setTimeout(() => refreshColorPreview(photo), 70);
  }

  async function refreshColorPreview(photo) {
    if (!photo || !photo.activeColorAlgo || !photo.algosDone[photo.activeColorAlgo]) return;
    const strength = Number($('color-strength-slider').value) / 100;
    const skinProtect = Number($('skin-protect-slider').value) / 100;
    const lumaPreserve = Number($('luma-preserve-slider').value) / 100;
    const engine = photo.activeColorAlgo === 'lut3d' ? 'lut3d' : 'bgu';

    try {
      const blob = await API.colorPreviewBlob({
        session_id: photo.sessionId,
        algo: photo.activeColorAlgo,
        engine,
        strength,
        skin_protect: skinProtect,
        luma_preserve: lumaPreserve
      });
      if (photo.colorPreviewUrl) URL.revokeObjectURL(photo.colorPreviewUrl);
      photo.colorPreviewUrl = URL.createObjectURL(blob);
      if (currentPhoto() && currentPhoto().sessionId === photo.sessionId) {
        $('main-canvas-img').src = photo.colorPreviewUrl;
        syncCompareSource();
      }
    } catch (_) {}
  }

  // ==================== Queue Polling & Drawer ====================
  async function refreshQueue() {
    try {
      const res = await API.getQueue();
      state.queueTasks = res.tasks || [];
      state.queueCounts = res.counts || { running: 0, queued: 0, done: 0, failed: 0 };

      const c = state.queueCounts;
      $('header-queue-counts').textContent = c.running + '/' + c.queued + '/' + c.done;
      const dot = $('header-queue-dot');
      if (c.running > 0) dot.className = 'dot warning';
      else if (c.failed > 0) dot.className = 'dot error';
      else if (c.done > 0) dot.className = 'dot success';
      else dot.className = 'dot outline';

      // Sync task progress/completion back onto photos in filmstrip
      let needFilmstrip = false;
      state.queueTasks.forEach((t) => {
        const photo = state.photos.find((p) => p.sessionId === t.session_id);
        if (!photo) return;
        if (t.status === 'running' && (photo.status !== 'processing' || Math.abs(photo.progress - t.progress) > 0.03)) {
          photo.status = 'processing';
          photo.progress = t.progress;
          needFilmstrip = true;
        } else if (t.status === 'queued' && photo.status !== 'queued') {
          photo.status = 'queued';
          needFilmstrip = true;
        } else if (t.status === 'completed' && photo.status !== 'done') {
          photo.status = 'done';
          photo.progress = 1;
          photo.proxyUrl = API.proxyUrl(photo.sessionId);
          photo.colorPreviewUrl = null;
          if (currentPhoto() && currentPhoto().sessionId === photo.sessionId) {
            $('main-canvas-img').src = photo.proxyUrl;
            syncCompareSource();
          }
          needFilmstrip = true;
        }
      });
      if (needFilmstrip) renderFilmstripGrid();
      renderQueueDrawer();
    } catch (_) {}
  }

  function renderQueueDrawer() {
    const list = $('queue-drawer-list');
    list.innerHTML = '';
    if (!state.queueTasks.length) {
      list.innerHTML = '<div class="t-body-md c-outline" style="padding: 16px; text-align: center;">当前队列为空，点击「加入队列」可无阻塞后台调度</div>';
      return;
    }

    state.queueTasks.forEach((t) => {
      const card = document.createElement('article');
      const pct = Math.round((t.progress || 0) * 100);
      card.className = 'queue-card' + (t.status === 'running' ? ' running' : (t.status === 'failed' ? ' failed' : ''));

      let statusHtml = '';
      let actionsHtml = '';
      if (t.status === 'running') {
        statusHtml = '<span class="t-mono-sm c-warning">' + pct + '%</span>';
        actionsHtml = '<button type="button" class="q-cancel-btn t-label-sm c-error">取消任务</button>';
      } else if (t.status === 'queued') {
        statusHtml = '<span class="t-label-sm c-variant">排队等待</span>';
        actionsHtml = '<button type="button" class="q-cancel-btn t-label-sm c-error">取消排队</button>';
      } else if (t.status === 'failed') {
        statusHtml = '<span class="t-label-sm c-error">执行失败</span>';
        actionsHtml = '<button type="button" class="q-retry-btn btn-danger" style="padding: 3px 10px;">一键重试</button>';
      } else if (t.status === 'cancelled') {
        statusHtml = '<span class="t-label-sm c-outline">已取消</span>';
        actionsHtml = '<button type="button" class="q-retry-btn btn-chip bordered">重新提交</button>';
      } else {
        statusHtml = '<span class="t-label-sm c-success">已完成</span>';
        actionsHtml = '<button type="button" class="q-apply-ps-btn btn-primary" style="padding: 3px 10px;">应用至 PS</button>';
      }

      card.innerHTML =
        '<div class="flex items-center justify-between gap-xs">' +
          '<span class="t-mono-sm c-surface truncate">' + escapeHtml(t.photo_name + ' · ' + t.task_label) + '</span>' +
          statusHtml +
        '</div>' +
        (t.status === 'running'
          ? '<div class="progress-track"><div class="progress-fill" style="width:' + pct + '%;"></div></div>'
          : '') +
        (t.error
          ? '<span class="t-label-sm c-error">' + escapeHtml(t.error) + '</span>'
          : '') +
        '<div class="flex items-center justify-end gap-sm">' + actionsHtml + '</div>';

      const cancelBtn = card.querySelector('.q-cancel-btn');
      if (cancelBtn) {
        cancelBtn.addEventListener('click', async () => {
          await API.cancelQueueTask(t.id);
          refreshQueue();
          showToast('已取消任务：' + t.photo_name);
        });
      }
      const retryBtn = card.querySelector('.q-retry-btn');
      if (retryBtn) {
        retryBtn.addEventListener('click', async () => {
          await API.retryQueueTask(t.id);
          refreshQueue();
          showToast('已重新提交任务：' + t.photo_name);
        });
      }
      const applyBtn = card.querySelector('.q-apply-ps-btn');
      if (applyBtn) {
        applyBtn.addEventListener('click', async () => {
          await writeSessionToPS(t.session_id, t.photo_name + ' · ' + t.task_label);
        });
      }

      list.appendChild(card);
    });
  }

  // ==================== Write to PS & LUT Layer ====================
  async function writeSessionToPS(sessionId, label) {
    try {
      const photo = state.photos.find((p) => p.sessionId === sessionId);
      // If active color preview has not been baked into master yet, bake it losslessly first!
      if (photo && photo.colorPreviewUrl && photo.activeColorAlgo && photo.algosDone[photo.activeColorAlgo]) {
        await API.colorApply({
          session_id: sessionId,
          algo: photo.activeColorAlgo,
          engine: photo.activeColorAlgo === 'lut3d' ? 'lut3d' : 'bgu',
          strength: Number($('color-strength-slider').value) / 100,
          skin_protect: Number($('skin-protect-slider').value) / 100,
          luma_preserve: Number($('luma-preserve-slider').value) / 100
        });
        photo.colorPreviewUrl = null;
        photo.proxyUrl = API.proxyUrl(sessionId);
      }

      showToast('正在导出全尺寸无损图像并写入 Photoshop...');
      const buf = await API.exportImageBuffer(sessionId, 'png');
      const nonDestructive = !state.settings || state.settings.ps_sync.non_destructive;
      const res = await PS.writeResultToPS(buf, {
        nonDestructive,
        layerName: 'ComfyPS · ' + (label || 'AI 精修')
      });
      showToast(res.mode === 'download'
        ? '浏览器预览模式：已下载全尺寸无损 PNG'
        : ('已写入 Photoshop ' + (nonDestructive ? '智能对象图层' : '新图层')));
    } catch (err) {
      showToast('写入 PS 失败：' + err.message);
    }
  }

  async function writeLutLayerToPS() {
    const photo = currentPhoto();
    if (!photo) {
      showToast('请先载入客片并计算追色效果');
      return;
    }
    const algo = photo.activeColorAlgo || (photo.algosDone.lut3d ? 'lut3d' : (photo.algosDone.tone ? 'tone' : (photo.algosDone.qwen ? 'qwen' : null)));
    if (!algo) {
      showToast('请先点击某项追色算法的「计算」生成 3D LUT');
      return;
    }

    const strength = Number($('color-strength-slider').value) / 100;
    const useColorLookup = $('lut-layer-toggle').checked;
    try {
      if (useColorLookup) {
        const cubeText = await API.exportCubeLutText(photo.sessionId, strength, algo);
        const res = await PS.applyCubeLutToPS(cubeText, {
          title: 'ComfyPS_' + (state.selectedSample ? state.selectedSample.id : 'grade') + '_' + algo,
          sampleName: state.selectedSample ? state.selectedSample.title : algo
        });
        showToast(res.mode === 'download'
          ? '浏览器预览模式：已下载 33³ 3D LUT (.cube)'
          : '已生成 3D LUT (.cube) 并映射至 PS 颜色查找调整图层');
      } else {
        await writeSessionToPS(photo.sessionId, 'AI 追色');
      }
    } catch (err) {
      showToast('写入 LUT 图层失败：' + err.message);
    }
  }

  // ==================== Settings Center ====================
  async function loadSettings() {
    try {
      const res = await API.getSettings();
      state.settings = res.settings;
      state.pipelines = res.pipelines || [];
      applySettingsToWorkbench();
      renderPresetsInWorkbench();
    } catch (_) {}
  }

  function applySettingsToWorkbench() {
    if (!state.settings) return;
    const sp = state.settings.sample_predict;
    if (sp) {
      $('color-strength-slider').value = String(sp.default_color_strength);
      $('color-strength-val').textContent = sp.default_color_strength + '%';
      $('skin-protect-slider').value = String(sp.default_skin_protect);
      $('skin-protect-val').textContent = sp.default_skin_protect + '%';
    }
  }

  function renderPresetsInWorkbench() {
    const presets = (state.settings && state.settings.presets) || [];
    const removeBox = $('remove-presets-list');
    const editBox = $('edit-presets-list');
    removeBox.innerHTML = '';
    editBox.innerHTML = '';

    const remList = presets.filter((p) => p.category === 'remove');
    const editList = presets.filter((p) => p.category === 'edit');

    remList.forEach((p, idx) => {
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'preset-chip' + (idx === 0 ? ' active' : '');
      btn.textContent = p.title;
      btn.addEventListener('click', () => {
        removeBox.querySelectorAll('.preset-chip').forEach((c) => c.classList.remove('active'));
        btn.classList.add('active');
        $('remove-prompt-input').value = p.prompt;
      });
      removeBox.appendChild(btn);
    });

    editList.forEach((p) => {
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'btn-chip bordered';
      btn.style.padding = '6px 8px';
      btn.textContent = p.title;
      btn.addEventListener('click', () => {
        $('edit-prompt-input').value = p.prompt;
      });
      editBox.appendChild(btn);
    });
  }

  async function loadSettingsViewData() {
    await loadSettings();
    const s = state.settings;
    if (s) {
      $('cfg-rust-url').value = API.getBaseUrl();
      $('cfg-comfy-url').value = s.backend.comfyui_url;
      $('concurrency-slider').value = String(s.backend.max_undo_steps);
      $('concurrency-val').textContent = s.backend.max_undo_steps + ' 步';
      $('settings-undo-summary').textContent = '已启用 · ' + s.backend.max_undo_steps + ' 步快照';
      $('timeout-slider').value = String(s.backend.inference_timeout_secs);
      $('timeout-val').textContent = s.backend.inference_timeout_secs + ' s';
      $('settings-header-host').textContent = API.getBaseUrl().replace(/^https?:\/\//i, '');

      $('cfg-non-destructive').checked = s.ps_sync.non_destructive;
      $('cfg-auto-sync-sel').checked = s.ps_sync.auto_sync_selection;

      $('cfg-auto-predict').checked = s.sample_predict.auto_predict_on_import;
      $('cfg-new-boost').checked = s.sample_predict.seasonal_new_boost;
      $('cfg-skin-priority').checked = s.sample_predict.skin_protect_priority;
      $('cfg-color-weight-slider').value = String(s.sample_predict.default_color_strength);
      $('cfg-color-weight-val').textContent = s.sample_predict.default_color_strength + '%';
      $('cfg-skin-protect-slider').value = String(s.sample_predict.default_skin_protect);
      $('cfg-skin-protect-val').textContent = s.sample_predict.default_skin_protect + '%';
      $('cfg-predict-threshold-slider').value = String(s.sample_predict.min_predict_threshold);
      $('cfg-predict-threshold-val').textContent = s.sample_predict.min_predict_threshold + '%';
    }

    // Embedded pipelines
    const pList = $('embedded-pipelines-list');
    pList.innerHTML = '';
    const iconByIdx = ['auto_fix_high', 'edit_square', 'palette'];
    state.pipelines.forEach((p, idx) => {
      const card = document.createElement('article');
      card.className = 'settings-card flex items-center justify-between gap-md';
      card.style.padding = '12px';
      card.innerHTML =
        '<div class="flex items-center gap-md">' +
          '<div class="brand-mark" style="width:40px;height:40px;background:var(--surface-container-high);color:var(--primary);">' +
            Icons.iconSvg(iconByIdx[idx] || 'hub', 18) +
          '</div>' +
          '<div class="flex flex-col gap-xs">' +
            '<div class="flex items-center gap-sm">' +
              '<h3 class="t-title-sm c-surface">' + escapeHtml(p.name) + '</h3>' +
              '<span class="t-mono-sm c-primary">' + escapeHtml(p.id) + '</span>' +
            '</div>' +
            '<p class="t-body-md c-variant">' + escapeHtml(p.description) + '</p>' +
          '</div>' +
        '</div>' +
        '<span class="btn-chip bordered shrink-0 c-success">' + escapeHtml(p.status) + '</span>';
      pList.appendChild(card);
    });

    renderSettingsPresetsList();
    renderShortcutsList();
    refreshCacheStats();
    runBackendConnectionTest(true);
  }

  function renderSettingsPresetsList() {
    const list = $('settings-presets-list');
    list.innerHTML = '';
    const presets = (state.settings && state.settings.presets) || [];
    const catLabel = { remove: 'AI 移除', edit: 'AI 编辑', color: 'AI 追色' };
    presets.forEach((p) => {
      const row = document.createElement('div');
      row.className = 'settings-card flex flex-col gap-xs';
      row.style.padding = '12px';
      row.innerHTML =
        '<div class="flex items-center justify-between gap-sm">' +
          '<span class="t-title-sm c-surface">' + escapeHtml(p.title) + '</span>' +
          '<div class="flex items-center gap-xs">' +
            '<span class="btn-chip c-primary">' + (catLabel[p.category] || 'AI 移除') + '</span>' +
            '<button type="button" class="del-preset-btn icon-mini-btn c-error" title="删除预设">' + Icons.iconSvg('delete', 14) + '</button>' +
          '</div>' +
        '</div>' +
        '<p class="t-body-md c-variant">' + escapeHtml(p.prompt) + '</p>';
      row.querySelector('.del-preset-btn').addEventListener('click', async () => {
        try {
          await API.deletePreset(p.id);
          await loadSettings();
          renderSettingsPresetsList();
          showToast('已删除预设：' + p.title);
        } catch (err) {
          showToast('删除失败：' + err.message);
        }
      });
      list.appendChild(row);
    });
  }

  function renderShortcutsList() {
    const box = $('shortcuts-list');
    box.innerHTML = '';
    const map = (state.settings && state.settings.shortcuts) || {};
    SHORTCUT_META.forEach((item) => {
      const row = document.createElement('div');
      row.className = 'shortcut-row';
      const val = map[item.key] || item.def;
      row.innerHTML =
        '<span class="t-title-sm c-surface">' + escapeHtml(item.label) + '</span>' +
        '<button type="button" class="shortcut-key-btn" data-sc-key="' + item.key + '">' + escapeHtml(val) + '</button>';
      const btn = row.querySelector('.shortcut-key-btn');
      btn.addEventListener('click', () => {
        state.listeningShortcutBtn = btn;
        btn.textContent = '请按键...';
        btn.classList.add('listening');
      });
      box.appendChild(row);
    });
  }

  async function refreshCacheStats() {
    try {
      const st = await API.getCacheStats();
      $('cache-stats-label').textContent =
        '已占用 ' + st.formatted + ' · ' + st.session_count + ' 个活跃会话 · ' + st.path;
    } catch (_) {
      $('cache-stats-label').textContent = '无法读取缓存状态';
    }
  }

  async function runBackendConnectionTest(silent) {
    const el = $('ws-latency');
    el.textContent = '握手中...';
    el.className = 't-mono-sm c-warning';
    try {
      const res = await API.testBackend();
      if (res.ok) {
        el.textContent = '已连接 · ' + res.latency_ms + ' ms';
        el.className = 't-mono-sm c-success';
        $('settings-gpu-label').textContent = 'Qwen-Image 2.1 · ' + (res.gpu_name || 'GPU');
        $('settings-header-dot').className = 'dot success';
        $('settings-header-text').textContent = 'Rust 引擎在线';
        if (!silent) showToast('ComfyUI 节点握手成功 (延迟 ' + res.latency_ms + 'ms)');
      } else {
        el.textContent = '下游未就绪 (' + res.latency_ms + 'ms)';
        el.className = 't-mono-sm c-warning';
        if (!silent) showToast('Rust 在线，但 ComfyUI 未就绪：' + (res.error || ''));
      }
    } catch (err) {
      el.textContent = '连接失败';
      el.className = 't-mono-sm c-error';
      $('settings-header-dot').className = 'dot error';
      $('settings-header-text').textContent = 'Rust 离线';
      if (!silent) showToast('无法连接 Rust 后端：' + err.message);
    }
  }

  async function saveAllSettings() {
    const newRustUrl = $('cfg-rust-url').value.trim();
    if (newRustUrl) API.setBaseUrl(newRustUrl);

    const payload = {
      backend: {
        rust_url: API.getBaseUrl(),
        comfyui_url: $('cfg-comfy-url').value.trim() || 'http://127.0.0.1:8188',
        max_undo_steps: Number($('concurrency-slider').value) || 50,
        inference_timeout_secs: Number($('timeout-slider').value) || 120
      },
      ps_sync: {
        non_destructive: $('cfg-non-destructive').checked,
        auto_sync_selection: $('cfg-auto-sync-sel').checked,
        cache_dir: (state.settings && state.settings.ps_sync.cache_dir) || 'data/cache'
      },
      sample_predict: {
        auto_predict_on_import: $('cfg-auto-predict').checked,
        seasonal_new_boost: $('cfg-new-boost').checked,
        skin_protect_priority: $('cfg-skin-priority').checked,
        default_color_strength: Number($('cfg-color-weight-slider').value) || 78,
        default_skin_protect: Number($('cfg-skin-protect-slider').value) || 85,
        min_predict_threshold: Number($('cfg-predict-threshold-slider').value) || 75
      },
      presets: (state.settings && state.settings.presets) || [],
      shortcuts: (state.settings && state.settings.shortcuts) || {}
    };

    try {
      const res = await API.saveSettings(payload);
      state.settings = res.settings;
      applySettingsToWorkbench();
      $('settings-header-host').textContent = API.getBaseUrl().replace(/^https?:\/\//i, '');
      $('settings-undo-summary').textContent = '已启用 · ' + payload.backend.max_undo_steps + ' 步快照';
      checkHealth();
      showToast('全部后端与工作流配置已保存并热生效');
    } catch (err) {
      showToast('保存配置失败：' + err.message);
    }
  }

  // ==================== Split Comparison ====================
  function syncCompareSource() {
    const photo = currentPhoto();
    const beforeImg = $('compare-before-img');
    const beforeBadge = $('compare-before-badge');
    if (state.compareMode === 'sample' && state.selectedSample) {
      beforeImg.src = API.fullUrl(state.selectedSample.image_url);
      beforeImg.classList.add('cover');
      beforeBadge.textContent = '样片 · ' + state.selectedSample.title;
    } else if (photo) {
      beforeImg.src = photo.originalUrl;
      beforeImg.classList.remove('cover');
      beforeBadge.textContent = '原图';
    }
  }

  function setCompareActive(active) {
    state.compareActive = active;
    syncCompareSource();
    $('compare-before-layer').classList.toggle('hidden', !active);
    $('compare-divider').classList.toggle('hidden', !active);
    $('compare-mode-bar').classList.toggle('hidden', !active);
    $('compare-after-badge').classList.toggle('hidden', !active);
    $('compare-slider-input').classList.toggle('hidden', !active);
    $('compare-btn').classList.toggle('active', active);
  }

  // ==================== Tool Selection & Undo/Redo ====================
  function selectTool(tool) {
    state.currentTool = tool;
    $$('.tool-btn[data-tool]').forEach((b) => {
      b.classList.toggle('active', b.dataset.tool === tool);
    });
    maskCanvas.style.cursor = tool === 'pan' ? 'grab' : 'crosshair';
  }

  async function performUndo() {
    if (state.maskUndoStack.length > 0) {
      const cur = alphaCtx.getImageData(0, 0, alphaCanvas.width, alphaCanvas.height);
      state.maskRedoStack.push(cur);
      const prev = state.maskUndoStack.pop();
      alphaCtx.putImageData(prev, 0, 0);
      renderMaskOverlay();
      persistActiveMaskDebounced();
      showToast('已撤销上一步遮罩笔触');
      return;
    }
    const photo = currentPhoto();
    if (!photo) return;
    try {
      const res = await API.undo(photo.sessionId);
      if (res.ok) {
        photo.undoCount = res.undo_count;
        photo.redoCount = res.redo_count;
        photo.colorPreviewUrl = null;
        photo.proxyUrl = API.proxyUrl(photo.sessionId);
        $('main-canvas-img').src = photo.proxyUrl;
        syncCompareSource();
        showToast('已撤销上一步精修 (剩余 ' + res.undo_count + ' 步)');
      } else {
        showToast('已回到初始原图，无可撤销步骤');
      }
    } catch (err) {
      showToast('撤销失败：' + err.message);
    }
  }

  async function performRedo() {
    if (state.maskRedoStack.length > 0) {
      const cur = alphaCtx.getImageData(0, 0, alphaCanvas.width, alphaCanvas.height);
      state.maskUndoStack.push(cur);
      const next = state.maskRedoStack.pop();
      alphaCtx.putImageData(next, 0, 0);
      renderMaskOverlay();
      persistActiveMaskDebounced();
      showToast('已重做遮罩笔触');
      return;
    }
    const photo = currentPhoto();
    if (!photo) return;
    try {
      const res = await API.redo(photo.sessionId);
      if (res.ok) {
        photo.undoCount = res.undo_count;
        photo.redoCount = res.redo_count;
        photo.colorPreviewUrl = null;
        photo.proxyUrl = API.proxyUrl(photo.sessionId);
        $('main-canvas-img').src = photo.proxyUrl;
        syncCompareSource();
        showToast('已重做精修步骤');
      } else {
        showToast('当前已是最新步骤');
      }
    } catch (err) {
      showToast('重做失败：' + err.message);
    }
  }

  // ==================== Health Check ====================
  async function checkHealth() {
    const dot = $('wb-status-dot');
    const txt = $('wb-status-text');
    try {
      const h = await API.health();
      if (h.sd_ready) {
        dot.className = 'dot success';
        txt.textContent = 'Rust · Qwen 2.1';
      } else {
        dot.className = 'dot warning';
        txt.textContent = 'Rust 在线 · 推理待机';
      }
    } catch (_) {
      dot.className = 'dot error';
      txt.textContent = 'Rust 未连接';
    }
  }

  function escapeHtml(str) {
    return String(str == null ? '' : str)
      .replace(/&/g, '&amp;')
      .replace(/</g, '&lt;')
      .replace(/>/g, '&gt;')
      .replace(/"/g, '&quot;');
  }

  // ==================== Event Bindings ====================
  function bindEvents() {
    // View navigation
    $('open-full-sample-pool-btn').addEventListener('click', () => switchView('sample-pool'));
    $('drawer-open-pool-btn').addEventListener('click', () => {
      $('sample-drawer').classList.add('hidden');
      switchView('sample-pool');
    });
    $('rail-settings-btn').addEventListener('click', () => switchView('settings'));
    $('pool-back-btn').addEventListener('click', () => switchView('workbench'));
    $('settings-back-btn').addEventListener('click', () => switchView('workbench'));

    // Read PS Doc
    async function handleReadPs() {
      try {
        showToast(PS.isUXP ? '正在读取 Photoshop 当前文档...' : '请选择要载入的客片图像...');
        const autoSyncSel = !state.settings || state.settings.ps_sync.auto_sync_selection;
        const doc = await PS.readActiveDocument({ autoSyncSelection: autoSyncSel });
        if (!doc) return;
        await ingestPhotoBuffer(doc.buffer, doc.name, doc.mime, doc.selectionMaskDataUrl);
        showToast((doc.fromPS ? '已读取 PS 文档：' : '已载入客片：') + doc.name);
      } catch (err) {
        showToast('读取文档失败：' + err.message);
      }
    }
    $('import-ps-doc-btn').addEventListener('click', handleReadPs);
    $('empty-read-ps-btn').addEventListener('click', handleReadPs);

    // Import client photos folder/batch
    async function handleImportFolder() {
      try {
        const files = await PS.pickClientPhotos();
        if (!files || !files.length) return;
        showToast('正在导入 ' + files.length + ' 张客片...');
        for (const f of files) {
          await ingestPhotoBuffer(f.buffer, f.name, f.mime, null);
        }
        showToast('已导入 ' + files.length + ' 张客片并完成 AI 样片匹配');
      } catch (err) {
        showToast('导入失败：' + err.message);
      }
    }
    $('import-folder-btn').addEventListener('click', handleImportFolder);
    $('empty-import-folder-btn').addEventListener('click', handleImportFolder);

    // Photo prev/next & done toggle
    ['prev-photo-btn', 'bottom-prev-btn'].forEach((id) =>
      $(id).addEventListener('click', () => selectPhotoByIndex(state.currentPhotoIdx - 1))
    );
    ['next-photo-btn', 'bottom-next-btn'].forEach((id) =>
      $(id).addEventListener('click', () => selectPhotoByIndex(state.currentPhotoIdx + 1))
    );
    $('mark-done-btn').addEventListener('click', () => {
      const p = currentPhoto();
      if (!p) return;
      p.status = p.status === 'done' ? 'pending' : 'done';
      renderFilmstripGrid();
      showToast((p.status === 'done' ? '已标为「已完成」：' : '已退回「待修」：') + p.name);
    });

    // Grid drawer & filters
    $('toggle-grid-drawer-btn').addEventListener('click', () => setGridDrawerOpen(!state.gridDrawerOpen));
    $('close-filmstrip-grid-btn').addEventListener('click', () => setGridDrawerOpen(false));
    $$('.grid-filter-btn').forEach((btn) => {
      btn.addEventListener('click', () => {
        state.gridFilter = btn.dataset.gridFilter;
        $$('.grid-filter-btn').forEach((b) => b.classList.toggle('active', b === btn));
        renderFilmstripGrid();
      });
    });

    // Right module tabs (移除 / 编辑 / 追色)
    $$('.module-tab').forEach((tab) => {
      tab.addEventListener('click', () => {
        const target = tab.dataset.panel;
        state.activeTab = target;
        $$('.module-tab').forEach((t) => {
          t.classList.toggle('active', t === tab);
          t.setAttribute('aria-selected', String(t === tab));
        });
        ['panel-remove', 'panel-edit', 'panel-color'].forEach((pid) => {
          $(pid).classList.toggle('hidden', pid !== target);
        });
        $('shared-mask-context').classList.toggle('hidden', target === 'panel-color');
      });
    });

    // Tool rail
    $$('.tool-btn[data-tool]').forEach((btn) => {
      btn.addEventListener('click', () => {
        selectTool(btn.dataset.tool);
        showToast('已切换工具：' + btn.dataset.toolLabel);
      });
    });

    // Top mask flow bar
    $('undo-btn').addEventListener('click', performUndo);
    $('redo-btn').addEventListener('click', performRedo);
    $('invert-mask-btn').addEventListener('click', () => {
      invertMaskBuffer();
      showToast('已反选当前遮罩');
    });
    $('clear-mask-btn').addEventListener('click', () => {
      clearMaskBuffer();
      showToast('已清空当前遮罩');
    });
    $('toggle-pip-btn').addEventListener('click', () => {
      $('ref-pip-box').classList.toggle('hidden');
    });

    // Shared Mask Context controls
    $$('.mask-preview-btn').forEach((btn) => {
      btn.addEventListener('click', () => {
        state.maskPreviewMode = btn.dataset.previewMode;
        $$('.mask-preview-btn').forEach((b) => b.classList.toggle('active', b === btn));
        renderMaskOverlay();
        showToast(state.maskPreviewMode === 'alpha' ? '已切换 Alpha 软通道预览' : '已切换红膜遮罩预览');
      });
    });
    $$('.rmbg-quick-btn').forEach((btn) => {
      btn.addEventListener('click', () => runQuickMaskMode(btn.dataset.maskMode, btn.dataset.maskName));
    });

    $('edge-expand-slider').addEventListener('input', (e) => {
      const v = Number(e.target.value);
      $('edge-expand-val').textContent = (v > 0 ? '+' : '') + v + ' px';
      scheduleMaskRefine();
    });
    $('alpha-tighten-slider').addEventListener('input', (e) => {
      $('alpha-tighten-val').textContent = e.target.value + ' %';
      scheduleMaskRefine();
    });
    $('feather-slider').addEventListener('input', (e) => {
      $('feather-val').textContent = e.target.value + ' px';
      scheduleMaskRefine();
    });
    $('brush-size-slider').addEventListener('input', (e) => {
      $('brush-size-val').textContent = e.target.value + ' px';
    });

    $$('.brush-repair-btn').forEach((btn) => {
      btn.addEventListener('click', () => {
        state.brushRepairMode = btn.dataset.repairMode;
        $$('.brush-repair-btn').forEach((b) => {
          const act = b === btn;
          b.classList.toggle('active', act);
          b.classList.toggle('bordered', !act);
        });
        selectTool(state.brushRepairMode === 'erase' ? 'eraser' : 'brush');
      });
    });

    // Material Guidance
    $('material-guide-toggle').addEventListener('click', () => {
      const btn = $('material-guide-toggle');
      const exp = btn.getAttribute('aria-expanded') === 'true';
      btn.setAttribute('aria-expanded', String(!exp));
      btn.querySelector('span').textContent = (exp ? '▸ ' : '▾ ') + '材质引导 (RMBG 3.0)';
      $('material-guide-body').classList.toggle('hidden', exp);
    });
    $$('.material-chip').forEach((chip) => {
      chip.addEventListener('click', () => {
        chip.classList.toggle('active');
        const selected = $$('.material-chip.active').map((c) => c.dataset.material);
        $('material-note-input').value = selected.join('、');
      });
    });
    $('recalc-rmbg-btn').addEventListener('click', () => {
      const mode = state.maskMode === 'bg' ? 'bg' : 'portrait';
      runQuickMaskMode(mode, mode === 'bg' ? '#3 背景环境' : '#2 人像主体');
    });

    // Remove & Edit actions
    $('enqueue-remove-btn').addEventListener('click', () => enqueueMaskTask('erase'));
    $('run-remove-now-btn').addEventListener('click', () => runImmediateMaskTask('erase'));
    $('enqueue-edit-btn').addEventListener('click', () => enqueueMaskTask('local_edit'));
    $('run-edit-now-btn').addEventListener('click', () => runImmediateMaskTask('local_edit'));
    $('cancel-immediate-btn').addEventListener('click', async () => {
      if (!state.activeImmediateJobId) return;
      const id = state.activeImmediateJobId;
      state.activeImmediateJobId = null;
      await API.cancelJob(id).catch(() => {});
      $('immediate-progress-box').classList.add('hidden');
      showToast('已请求中断推理任务');
    });

    // Color Grading algorithms
    $$('.algo-row').forEach((row) => {
      const algo = row.dataset.algo;
      row.querySelector('.algo-calc-btn').addEventListener('click', (e) => {
        e.stopPropagation();
        computeColorAlgo(algo, row, false);
      });
      row.querySelector('.algo-retry-btn').addEventListener('click', (e) => {
        e.stopPropagation();
        computeColorAlgo(algo, row, true);
      });
      row.addEventListener('click', async () => {
        const photo = currentPhoto();
        if (!photo) return;
        if (photo.algosDone && photo.algosDone[algo]) {
          photo.activeColorAlgo = algo;
          await refreshColorPreview(photo);
          renderAlgoRowsForPhoto(photo);
          showToast('已切换实时追色预览：' + row.dataset.algoName);
        } else {
          showToast('请先点击「计算」生成「' + row.dataset.algoName + '」效果');
        }
      });
    });

    $('color-strength-slider').addEventListener('input', (e) => {
      $('color-strength-val').textContent = e.target.value + '%';
      scheduleColorPreview();
    });
    $('skin-protect-slider').addEventListener('input', (e) => {
      $('skin-protect-val').textContent = e.target.value + '%';
      scheduleColorPreview();
    });
    $('luma-preserve-slider').addEventListener('input', (e) => {
      $('luma-preserve-val').textContent = e.target.value + '%';
      scheduleColorPreview();
    });

    $('quick-apply-rec-btn').addEventListener('click', async () => {
      const photo = currentPhoto();
      if (!photo) { showToast('请先载入客片'); return; }
      if (!state.selectedSample) { showToast('请先选择参考样片'); return; }
      // Switch to Color tab and run instant 3D LUT distillation right away!
      $('tab-color').click();
      const lutRow = document.querySelector('.algo-row[data-algo="lut3d"]');
      if (lutRow) computeColorAlgo('lut3d', lutRow, false);
    });

    $('batch-color-group-btn').addEventListener('click', async () => {
      if (!state.photos.length) { showToast('当前客片组为空'); return; }
      if (!state.selectedSample) { showToast('请先选择参考样片'); return; }
      const photo = currentPhoto();
      const algo = (photo && photo.activeColorAlgo) || 'lut3d';
      const strength = Number($('color-strength-slider').value) / 100;
      const skinProtect = Number($('skin-protect-slider').value) / 100;
      const lumaPreserve = Number($('luma-preserve-slider').value) / 100;
      const tasks = state.photos.map((p) => ({
        session_id: p.sessionId,
        photo_name: p.name,
        task_type: 'color_grade',
        color_algo: algo,
        sample_id: state.selectedSample.id,
        auto_apply_color: true,
        color_strength: strength,
        skin_protect: skinProtect,
        luma_preserve: lumaPreserve
      }));
      try {
        await API.enqueueTask({ tasks });
        await refreshQueue();
        openDrawer('queue');
        showToast('已提交整组 ' + tasks.length + ' 张客片追色至 Rust 后台队列');
      } catch (err) {
        showToast('批量提交失败：' + err.message);
      }
    });

    $('apply-lut-ps-btn').addEventListener('click', writeLutLayerToPS);
    $('apply-ps-btn').addEventListener('click', () => {
      const photo = currentPhoto();
      if (!photo) { showToast('当前未载入客片'); return; }
      writeSessionToPS(photo.sessionId, photo.name);
    });

    // Drawers (mutually exclusive)
    function openDrawer(which) {
      const qd = $('queue-drawer');
      const sd = $('sample-drawer');
      if (which === 'queue') {
        sd.classList.add('hidden');
        qd.classList.toggle('hidden');
        if (!qd.classList.contains('hidden')) refreshQueue();
      } else if (which === 'sample') {
        qd.classList.add('hidden');
        sd.classList.toggle('hidden');
        if (!sd.classList.contains('hidden')) loadSamples();
      }
    }
    $('toggle-queue-btn').addEventListener('click', () => openDrawer('queue'));
    $('close-queue-btn').addEventListener('click', () => $('queue-drawer').classList.add('hidden'));
    $('clear-queue-btn').addEventListener('click', async () => {
      await API.clearQueue().catch(() => {});
      refreshQueue();
      showToast('已清理完结任务记录');
    });

    $('toggle-sample-drawer-btn').addEventListener('click', () => openDrawer('sample'));
    $('open-sample-drawer-from-tab').addEventListener('click', () => {
      $('queue-drawer').classList.add('hidden');
      $('sample-drawer').classList.remove('hidden');
      loadSamples();
    });
    $('close-sample-btn').addEventListener('click', () => $('sample-drawer').classList.add('hidden'));
    $$('.sample-filter-btn').forEach((btn) => {
      btn.addEventListener('click', () => {
        state.drawerSampleFilter = btn.dataset.filter;
        $$('.sample-filter-btn').forEach((b) => b.classList.toggle('active', b === btn));
        renderSampleDrawerList();
      });
    });

    // Split Compare
    $('compare-btn').addEventListener('click', () => {
      if (!currentPhoto()) { showToast('请先载入客片'); return; }
      setCompareActive(!state.compareActive);
    });
    $$('.compare-mode-btn').forEach((btn) => {
      btn.addEventListener('click', () => {
        state.compareMode = btn.dataset.compareMode;
        $$('.compare-mode-btn').forEach((b) => b.classList.toggle('active', b === btn));
        syncCompareSource();
      });
    });
    $('compare-slider-input').addEventListener('input', (e) => {
      const pct = Number(e.target.value);
      $('compare-before-layer').style.clipPath = 'inset(0 ' + (100 - pct) + '% 0 0)';
      $('compare-divider').style.left = pct + '%';
    });

    // Sample Pool Full View controls
    $$('.cat-nav-btn').forEach((btn) => {
      btn.addEventListener('click', () => {
        state.poolCategory = btn.dataset.cat;
        $$('.cat-nav-btn').forEach((b) => b.classList.toggle('active', b === btn));
        loadSamples();
      });
    });
    $$('.scene-filter-btn').forEach((btn) => {
      btn.addEventListener('click', () => {
        state.poolScene = btn.dataset.scene;
        $$('.scene-filter-btn').forEach((b) => b.classList.toggle('active', b === btn));
        loadSamples();
      });
    });
    let searchTimer = null;
    $('sample-search').addEventListener('input', (e) => {
      state.poolSearch = e.target.value.trim();
      clearTimeout(searchTimer);
      searchTimer = setTimeout(() => loadSamples(), 200);
    });

    $('sync-company-btn').addEventListener('click', async () => {
      try {
        const res = await API.syncSamples();
        await loadSamples();
        showToast('同步完成：新增 ' + res.synced_count + ' 张，共 ' + res.total_count + ' 张（目录：' + res.sync_dir + '）');
      } catch (err) {
        showToast('同步失败：' + err.message);
      }
    });

    $('promote-btn').addEventListener('click', async () => {
      const sel = state.poolSelectedSample;
      if (!sel) return;
      await API.updateSample(sel.id, { category: 'regular', stage: '常规主打品' });
      await loadSamples();
      showToast('已将该阶段新片转为常规主打品');
    });
    $('pin-fav-btn').addEventListener('click', async () => {
      const sel = state.poolSelectedSample;
      if (!sel) return;
      await API.updateSample(sel.id, { pinned: !sel.pinned });
      await loadSamples();
      showToast(sel.pinned ? '已取消置顶' : '已置顶至常用样片');
    });
    $('delete-sample-btn').addEventListener('click', async () => {
      const sel = state.poolSelectedSample;
      if (!sel) return;
      await API.deleteSample(sel.id);
      state.poolSelectedSample = null;
      await loadSamples();
      showToast('已删除样片：' + sel.title);
    });
    $('set-color-ref-btn').addEventListener('click', () => {
      if (!state.poolSelectedSample) return;
      applyReferenceSample(state.poolSelectedSample, null);
      switchView('workbench');
      $('tab-color').click();
      showToast('已将该样片载入 AI 追色工作台');
    });
    $('open-float-ref-btn').addEventListener('click', () => {
      if (!state.poolSelectedSample) return;
      applyReferenceSample(state.poolSelectedSample, null);
      switchView('workbench');
      $('ref-pip-box').classList.remove('hidden');
      showToast('已固定为悬浮对比参考窗');
    });

    // Upload Sample Modal
    function openUploadSampleModal() {
      state.pendingSampleFile = null;
      $('picked-sample-file-name').textContent = '未选择文件';
      $('new-sample-title').value = '';
      $('new-sample-note').value = '';
      $('modal-upload-sample').classList.remove('hidden');
    }
    $('pool-upload-sample-btn').addEventListener('click', openUploadSampleModal);
    $('drawer-upload-sample-btn').addEventListener('click', openUploadSampleModal);
    ['close-sample-modal-btn', 'cancel-sample-modal-btn'].forEach((id) =>
      $(id).addEventListener('click', () => $('modal-upload-sample').classList.add('hidden'))
    );
    $('pick-sample-file-btn').addEventListener('click', async () => {
      const picked = await PS.pickSingleSampleImage();
      if (!picked) return;
      state.pendingSampleFile = picked;
      $('picked-sample-file-name').textContent = picked.name;
      if (!$('new-sample-title').value.trim()) {
        $('new-sample-title').value = picked.name.replace(/\.[^.]+$/, '');
      }
    });
    $('confirm-upload-sample-btn').addEventListener('click', async () => {
      if (!state.pendingSampleFile) {
        showToast('请先选择一张样片图片');
        return;
      }
      try {
        const b64 = 'data:' + state.pendingSampleFile.mime + ';base64,' + PS.arrayBufferToBase64(state.pendingSampleFile.buffer);
        const cat = $('new-sample-category').value;
        await API.addSample({
          title: $('new-sample-title').value.trim() || state.pendingSampleFile.name,
          category: cat,
          stage: cat === 'new' ? '阶段新片' : (cat === 'regular' ? '常规主打品' : '个人本地参考'),
          scene: $('new-sample-scene').value.trim(),
          note: $('new-sample-note').value.trim(),
          image_base64: b64
        });
        $('modal-upload-sample').classList.add('hidden');
        await loadSamples();
        showToast('样片已上传并提取色域特征');
      } catch (err) {
        showToast('上传样片失败：' + err.message);
      }
    });

    // Settings Center controls
    $$('.settings-nav-btn').forEach((btn) => {
      btn.addEventListener('click', () => {
        const tab = btn.dataset.settingsTab;
        $$('.settings-nav-btn').forEach((b) => b.classList.toggle('active', b === btn));
        $$('.settings-panel').forEach((p) => p.classList.toggle('hidden', p.id !== 'settings-panel-' + tab));
      });
    });

    $('concurrency-slider').addEventListener('input', (e) => { $('concurrency-val').textContent = e.target.value + ' 步'; });
    $('timeout-slider').addEventListener('input', (e) => { $('timeout-val').textContent = e.target.value + ' s'; });
    $('cfg-color-weight-slider').addEventListener('input', (e) => { $('cfg-color-weight-val').textContent = e.target.value + '%'; });
    $('cfg-skin-protect-slider').addEventListener('input', (e) => { $('cfg-skin-protect-val').textContent = e.target.value + '%'; });
    $('cfg-predict-threshold-slider').addEventListener('input', (e) => { $('cfg-predict-threshold-val').textContent = e.target.value + '%'; });

    $('test-conn-btn').addEventListener('click', () => {
      const rustUrl = $('cfg-rust-url').value.trim();
      if (rustUrl) API.setBaseUrl(rustUrl);
      runBackendConnectionTest(false);
    });
    $('save-all-settings-btn').addEventListener('click', saveAllSettings);
    $('clear-cache-btn').addEventListener('click', async () => {
      try {
        const res = await API.clearCache();
        await refreshCacheStats();
        showToast('已清理临时缓存 ' + res.freed_formatted);
      } catch (err) {
        showToast('清理缓存失败：' + err.message);
      }
    });

    // Add Prompt Preset modal
    $('open-add-preset-btn').addEventListener('click', () => {
      $('new-preset-title').value = '';
      $('new-preset-prompt').value = '';
      $('modal-add-preset').classList.remove('hidden');
    });
    ['close-preset-modal-btn', 'cancel-preset-modal-btn'].forEach((id) =>
      $(id).addEventListener('click', () => $('modal-add-preset').classList.add('hidden'))
    );
    $('confirm-add-preset-btn').addEventListener('click', async () => {
      try {
        await API.addPreset({
          title: $('new-preset-title').value.trim(),
          category: $('new-preset-category').value,
          prompt: $('new-preset-prompt').value.trim()
        });
        $('modal-add-preset').classList.add('hidden');
        await loadSettings();
        renderSettingsPresetsList();
        showToast('预设已保存并同步至精修工作台');
      } catch (err) {
        showToast('创建预设失败：' + err.message);
      }
    });

    $('reset-shortcuts-btn').addEventListener('click', () => {
      if (!state.settings) return;
      const defaults = {};
      SHORTCUT_META.forEach((m) => { defaults[m.key] = m.def; });
      state.settings.shortcuts = defaults;
      renderShortcutsList();
      showToast('已恢复默认快捷键，点击「保存全部配置」持久化');
    });

    // Global Keyboard Shortcuts
    window.addEventListener('keydown', (e) => {
      // Shortcut recorder mode inside Settings
      if (state.listeningShortcutBtn) {
        e.preventDefault();
        if (['Meta', 'Shift', 'Alt', 'Control'].includes(e.key)) return;
        const prefix = (e.ctrlKey ? '⌃' : '') + (e.altKey ? '⌥' : '') + (e.shiftKey ? '⇧' : '') + (e.metaKey ? '⌘' : '');
        const baseKey = e.key === 'Enter' ? 'Return' : (e.key.length === 1 ? e.key.toUpperCase() : e.key);
        const keyLabel = prefix + baseKey;
        const scKey = state.listeningShortcutBtn.dataset.scKey;
        state.listeningShortcutBtn.textContent = keyLabel;
        state.listeningShortcutBtn.classList.remove('listening');
        if (state.settings && state.settings.shortcuts) {
          state.settings.shortcuts[scKey] = keyLabel;
        }
        showToast('已更新快捷键为：' + keyLabel);
        state.listeningShortcutBtn = null;
        return;
      }

      if (state.view !== 'workbench') return;
      const tag = e.target && e.target.tagName;
      if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT') return;

      const lower = e.key.toLowerCase();
      if ((e.metaKey || e.ctrlKey) && lower === 'z') {
        e.preventDefault();
        if (e.shiftKey) performRedo(); else performUndo();
        return;
      }
      if (e.key === '[') { stepBrushSize(-4); return; }
      if (e.key === ']') { stepBrushSize(4); return; }
      if (lower === 'w') { selectTool('wand'); return; }
      if (lower === 'b') { selectTool('brush'); return; }
      if (lower === 'e') { selectTool('eraser'); return; }
      if (lower === 'l') { selectTool('lasso'); return; }
      if (lower === 'm') { selectTool('rect'); return; }
      if (lower === 'o') { selectTool('ellipse'); return; }
      if (lower === 'h') { selectTool('pan'); return; }
      if (lower === 'r') { runQuickMaskMode('portrait', '#2 人像主体'); return; }
      if (e.key === '\\') { if (currentPhoto()) setCompareActive(!state.compareActive); return; }
      if (e.key === 'ArrowLeft') { selectPhotoByIndex(state.currentPhotoIdx - 1); return; }
      if (e.key === 'ArrowRight') { selectPhotoByIndex(state.currentPhotoIdx + 1); return; }
      if (lower === 'g') { setGridDrawerOpen(!state.gridDrawerOpen); return; }
      if (lower === 'k') { $('mark-done-btn').click(); return; }
      if (e.key === 'Enter') {
        if (state.activeTab === 'panel-remove') enqueueMaskTask('erase');
        else if (state.activeTab === 'panel-edit') enqueueMaskTask('local_edit');
      }
    });
  }

  function stepBrushSize(delta) {
    const sl = $('brush-size-slider');
    const next = Math.min(120, Math.max(8, Number(sl.value) + delta));
    sl.value = String(next);
    $('brush-size-val').textContent = next + ' px';
    showToast('画笔大小：' + next + ' px');
  }

  // ==================== Init ====================
  async function init() {
    Icons.hydrateIcons(document);
    $('plugin-env-badge').textContent = PS.isUXP ? 'v2.4.0 · Photoshop UXP' : 'v2.4.0 · 浏览器预览模式';
    bindEvents();
    renderFilmstripGrid();
    await Promise.all([checkHealth(), loadSettings(), loadSamples(), refreshQueue()]);

    // Periodic queue & health refresh
    setInterval(() => {
      const qVisible = !$('queue-drawer').classList.contains('hidden');
      if (qVisible || state.queueCounts.running > 0 || state.queueCounts.queued > 0) {
        refreshQueue();
      }
    }, 1200);
    setInterval(checkHealth, 15000);
  }

  init();
})();
