/* SAM 3.1 Semantic & Enlarged HD Dialog Selection Controller — Props, Backgrounds & Blemishes -> Qwen-Image-2.1 */
(function (global) {
  const $ = (id) => document.getElementById(id);

  const QUICK_GROUPS = [
    {
      title: '大面积布景与织物（展平 / 换色 / 提亮）',
      tags: ['背景墙', '布幔/帘', '桌布', '地面', '地毯', '家具', '窗/门', '服装', '人物']
    },
    {
      title: '大类装饰与棚拍穿帮（消除 / 替换 / 整理）',
      tags: ['装饰道具', '绿植花艺', '灯具光源', '文字LOGO', '电线插座', '棚拍穿帮', '路人', '阴影反光']
    }
  ];

  const FLATTEN_TERMS = new Set(['桌布', '台布', '布料', '背景', '背景墙', '背景纸', '墙', '墙面', '布幔/帘', '布幔', '窗帘', '帘子', '床单', '地面', '地板', '地毯']);
  const CLOTH_TERMS = new Set(['衣服', '服装', '上衣', '外套', '礼服', '连衣裙', '裙子', '裙摆', '裤子', '围裙']);

  const segState = {
    docId: null,
    origW: 0,
    origH: 0,
    include: [],
    exclude: [],
    // Active point-selection channel (clicking "+ 新物体" bumps seq -> 物体2, 物体3...)
    pointSeq: 1,
    activePointChannel: '点选1',
    posPoints: [], // [{x: 0..1, y: 0..1}]
    negPoints: [], // [{x: 0..1, y: 0..1}]
    boxSeq: 0,
    basePreviewDataUrl: null,
    hdBasePreviewDataUrl: null,
    invert: false,
    useVitmatte: false,
    fillHoles: true,
    expandPx: 0,
    featherPx: 0,
    lastCoverageText: '',
    busy: false,
    browserFile: null,
    // Enlarged HD zoom dialog state
    zoomOpen: false,
    zoomTool: 'point', // 'point' | 'box'
    dragStart: null,   // {x, y} normalized
    dragCurr: null
  };

  let previewTimer = null;
  let smallClickTimer = null;

  function toast(msg, type) {
    if (global.LiteAppHooks && typeof global.LiteAppHooks.showToast === 'function') {
      global.LiteAppHooks.showToast(msg, type);
    }
  }

  function setStatus(kind, text) {
    const dot = $('seg-status-dot');
    const lbl = $('seg-status-text');
    if (dot) {
      dot.classList.remove('ready', 'busy', 'error');
      if (kind) dot.classList.add(kind);
    }
    if (lbl) lbl.textContent = text;
    const zSt = $('seg-zoom-status');
    if (zSt) zSt.textContent = text;
  }

  function currentLabelTitle() {
    const inc = segState.include.join('+');
    const exc = segState.exclude.length ? (' -' + segState.exclude.join('-')) : '';
    const base = (inc || '未选择') + exc;
    return segState.invert ? (base + '(反选)') : base;
  }

  function currentComposeBase(previewMaxSide) {
    const obj = {
      doc_id: segState.docId,
      include: segState.include,
      exclude: segState.exclude,
      use_vitmatte: segState.useVitmatte,
      fill_holes: segState.fillHoles,
      invert: segState.invert,
      expand_px: segState.expandPx,
      feather_px: segState.featherPx
    };
    if (previewMaxSide) obj.preview_max_side = previewMaxSide;
    return obj;
  }

  function isPointChannel(name) {
    return /^点选\d+$/.test(name) || /^框选\d+$/.test(name) || name === '点选物体';
  }

  function renderDotsInto(layerEl) {
    if (!layerEl) return;
    let html = '';
    segState.posPoints.forEach((p) => {
      html += '<div class="seg-pt-dot pos" style="left:' + (p.x * 100).toFixed(2) + '%;top:' + (p.y * 100).toFixed(2) + '%;"></div>';
    });
    segState.negPoints.forEach((p) => {
      html += '<div class="seg-pt-dot neg" style="left:' + (p.x * 100).toFixed(2) + '%;top:' + (p.y * 100).toFixed(2) + '%;"></div>';
    });
    layerEl.innerHTML = html;
  }

  function renderPointDots() {
    renderDotsInto($('seg-point-layer'));
    renderDotsInto($('seg-zoom-point-layer'));
  }

  function renderChipsInto(wrap, emptyHint) {
    if (!wrap) return;
    if (!segState.include.length && !segState.exclude.length) {
      wrap.innerHTML = '<span class="seg-active-empty">' + emptyHint + '</span>';
      return;
    }
    let html = '';
    segState.include.forEach((t) => {
      const label = (t === segState.activePointChannel && segState.posPoints.length)
        ? (t + '(' + segState.posPoints.length + '点)')
        : t;
      html += '<div role="button" tabindex="0" class="seg-active-pill inc" data-rem-inc="' + t + '">+' + label + ' ×</div>';
    });
    segState.exclude.forEach((t) => {
      html += '<div role="button" tabindex="0" class="seg-active-pill exc" data-rem-exc="' + t + '">-' + t + ' ×</div>';
    });
    wrap.innerHTML = html;

    wrap.querySelectorAll('[data-rem-inc]').forEach((el) => {
      el.addEventListener('click', () => {
        const t = el.getAttribute('data-rem-inc');
        segState.include = segState.include.filter((x) => x !== t);
        if (t === segState.activePointChannel) {
          segState.posPoints = [];
          segState.negPoints = [];
        }
        syncUiAndPreview(false);
      });
    });
    wrap.querySelectorAll('[data-rem-exc]').forEach((el) => {
      el.addEventListener('click', () => {
        const t = el.getAttribute('data-rem-exc');
        segState.exclude = segState.exclude.filter((x) => x !== t);
        syncUiAndPreview(false);
      });
    });
  }

  function renderActiveChips() {
    renderChipsInto($('seg-active-chips'), '双击预览图放大选区，或点下方词/打字回车');
    renderChipsInto($('seg-zoom-chips'), '点选模式：左键+扩选 · 右键/Alt-排除 | 框选模式：拖拽框住花纹物体');
  }

  function renderQuickGroups() {
    const box = $('seg-tag-matrix');
    if (!box) return;
    let html = '';
    for (let g = 0; g < QUICK_GROUPS.length; g++) {
      const grp = QUICK_GROUPS[g];
      html += '<div class="seg-tag-group">';
      html += '<div class="seg-tag-group-title">' + grp.title + '</div>';
      html += '<div class="seg-tag-row">';
      for (let i = 0; i < grp.tags.length; i++) {
        const t = grp.tags[i];
        const isInc = segState.include.includes(t);
        const isExc = segState.exclude.includes(t);
        let cls = 'seg-tag-pill';
        if (isInc) cls += ' inc';
        else if (isExc) cls += ' exc';
        const prefix = isInc ? '+' : (isExc ? '-' : '');
        html += '<div role="button" tabindex="0" class="' + cls + '" data-term="' + t + '">' + prefix + t + '</div>';
      }
      html += '</div></div>';
    }
    box.innerHTML = html;

    box.querySelectorAll('.seg-tag-pill').forEach((el) => {
      el.addEventListener('click', (ev) => {
        const term = el.getAttribute('data-term');
        if (!term) return;
        toggleTerm(term, Boolean(ev.altKey || ev.shiftKey));
      });
      el.addEventListener('contextmenu', (ev) => {
        ev.preventDefault();
        const term = el.getAttribute('data-term');
        if (term) toggleTerm(term, true);
      });
    });
  }

  function syncUiOnly() {
    renderActiveChips();
    renderQuickGroups();
    renderPointDots();
    const invBtn = $('seg-btn-invert');
    if (invBtn) invBtn.classList.toggle('active', segState.invert);
    const zInv = $('seg-zoom-invert');
    if (zInv) zInv.classList.toggle('active', segState.invert);
    const vitChk = $('seg-chk-vitmatte');
    if (vitChk) vitChk.checked = segState.useVitmatte;
    const fillChk = $('seg-chk-fill-holes');
    if (fillChk) fillChk.checked = segState.fillHoles;
    const zFill = $('seg-zoom-fill-holes');
    if (zFill) zFill.checked = segState.fillHoles;

    const mPt = $('seg-zoom-mode-point');
    const mBx = $('seg-zoom-mode-box');
    if (mPt) mPt.classList.toggle('active', segState.zoomTool === 'point');
    if (mBx) mBx.classList.toggle('active', segState.zoomTool === 'box');
  }

  function showPreviewImage(dataUrl, metaText) {
    const stage = $('seg-preview-stage');
    const img = $('seg-preview-img');
    const empty = $('seg-preview-empty');
    const meta = $('seg-preview-meta');
    if (img && dataUrl) {
      img.src = dataUrl;
      if (stage) stage.classList.remove('hidden');
      if (empty) empty.classList.add('hidden');
    }
    if (meta) meta.textContent = metaText || '';
    renderPointDots();
  }

  function fitZoomStage() {
    const vp = $('seg-zoom-viewport');
    const stage = $('seg-zoom-stage');
    const zImg = $('seg-zoom-img');
    if (!stage || !zImg) return;
    const ow = segState.origW || zImg.naturalWidth || 1000;
    const oh = segState.origH || zImg.naturalHeight || 1000;
    const pad = 24;
    const availW = (vp && vp.clientWidth > 120) ? (vp.clientWidth - pad) : 1032;
    const availH = (vp && vp.clientHeight > 120) ? (vp.clientHeight - pad) : 676;
    const scale = Math.min(availW / ow, availH / oh);
    const fitW = Math.max(60, Math.round(ow * scale));
    const fitH = Math.max(60, Math.round(oh * scale));
    stage.style.width = fitW + 'px';
    stage.style.height = fitH + 'px';
    zImg.style.width = fitW + 'px';
    zImg.style.height = fitH + 'px';
  }

  function showZoomImage(dataUrl) {
    const zImg = $('seg-zoom-img');
    if (zImg && dataUrl) {
      zImg.src = dataUrl;
    }
    fitZoomStage();
    renderPointDots();
  }

  function showBasePreviewOrEmpty() {
    if (segState.basePreviewDataUrl) {
      showPreviewImage(segState.basePreviewDataUrl, '双击放大精选 · 左键点物体');
    } else {
      const stage = $('seg-preview-stage');
      const empty = $('seg-preview-empty');
      const meta = $('seg-preview-meta');
      if (stage) stage.classList.add('hidden');
      if (empty) empty.classList.remove('hidden');
      if (meta) meta.textContent = '';
    }
    if (segState.zoomOpen && (segState.hdBasePreviewDataUrl || segState.basePreviewDataUrl)) {
      showZoomImage(segState.hdBasePreviewDataUrl || segState.basePreviewDataUrl);
    }
  }

  async function ensureDocumentPrepared(force) {
    const preferJpeg = global.SegClient.isRemoteGateway();
    const cap = await global.PSLiteBridge.captureForSeg({
      maxSide: preferJpeg ? 1280 : 2048,
      preferJpeg,
      browserFile: (!global.PSLiteBridge.isUXP && !force) ? segState.browserFile : null
    });
    if (!cap) {
      setStatus('', '未选择图片');
      return false;
    }
    if (cap.browserFile) segState.browserFile = cap.browserFile;

    const info = await global.SegClient.segPrepare(cap, { force: Boolean(force) });
    const docChanged = segState.docId !== info.doc_id || !info.cache_hit;
    segState.docId = info.doc_id;
    segState.origW = info.orig_width || cap.origW;
    segState.origH = info.orig_height || cap.origH;
    if (docChanged) {
      segState.posPoints = [];
      segState.negPoints = [];
      segState.pointSeq = 1;
      segState.activePointChannel = '点选1';
      segState.boxSeq = 0;
      segState.hdBasePreviewDataUrl = null;
      segState.include = segState.include.filter((x) => !isPointChannel(x));
      segState.lastCoverageText = '';
    }

    try {
      const baseUrl = await global.SegClient.segBasePreviewUrl(segState.docId, 360);
      if (baseUrl) segState.basePreviewDataUrl = baseUrl;
    } catch (_) {}

    setStatus(
      'ready',
      '画布就绪 ' + (segState.origW ? (segState.origW + '×' + segState.origH) : (info.work_width + '×' + info.work_height))
        + ' · SAM 3.1'
    );
    if (!segState.include.length) {
      showBasePreviewOrEmpty();
    }
    return true;
  }

  async function runQueryAndPreview(forceQuery) {
    const textTerms = segState.include.concat(segState.exclude).filter((t) => !isPointChannel(t));
    const hasPoints = segState.include.includes(segState.activePointChannel) && segState.posPoints.length > 0;
    if (!textTerms.length && !hasPoints && !segState.include.length) {
      showBasePreviewOrEmpty();
      return;
    }
    if (segState.busy) return;
    segState.busy = true;
    try {
      if (!segState.docId) {
        setStatus('busy', '同步 PS 画布...');
        const ok = await ensureDocumentPrepared(false);
        if (!ok) return;
      }

      if (textTerms.length) {
        setStatus('busy', 'SAM 3.1 识别「' + textTerms.join(' / ') + '」中...');
        const qres = await global.SegClient.segQuery(segState.docId, textTerms, {
          useVitmatte: segState.useVitmatte,
          force: Boolean(forceQuery)
        });
        const items = Array.isArray(qres.items) ? qres.items : [];
        const allCached = items.length > 0 && items.every((x) => x.cache_hit);
        const firstCov = items.length ? Number(items[0].coverage_pct || 0).toFixed(1) : '0.0';
        const timeTag = allCached ? '缓存命中' : (qres.elapsed_ms + 'ms');
        segState.lastCoverageText = (textTerms.length === 1 && !hasPoints) ? (firstCov + '%') : '';
        setStatus('ready', '就绪 ' + timeTag + ' · SAM 3.1' + (segState.useVitmatte ? '+ViTMatte' : ''));
      }

      if (hasPoints && forceQuery) {
        setStatus('busy', 'SAM 3.1 点选扩选中...');
        const pres = await global.SegClient.segPoints(
          segState.docId,
          segState.posPoints,
          segState.negPoints,
          { channel: segState.activePointChannel, useVitmatte: segState.useVitmatte }
        );
        const it = pres && pres.item;
        if (it) {
          segState.lastCoverageText = Number(it.coverage_pct || 0).toFixed(1) + '%';
          setStatus('ready', '点选就绪 ' + it.elapsed_ms + 'ms · ' + segState.lastCoverageText);
        }
      }

      await refreshPreview();
    } catch (err) {
      const msg = err && err.message ? err.message : String(err);
      setStatus('error', '失败: ' + msg);
      toast('语义识别失败：' + msg, 'error');
    } finally {
      segState.busy = false;
    }
  }

  async function handlePointClickOn(imgEl, ev, isNegative) {
    if (segState.busy) return;
    if (!segState.docId) {
      await syncCanvasNow(false);
      return;
    }
    if (!imgEl) return;
    const rect = imgEl.getBoundingClientRect();
    if (!rect || rect.width <= 0 || rect.height <= 0) return;

    const nx = Math.max(0, Math.min(1, (ev.clientX - rect.left) / rect.width));
    const ny = Math.max(0, Math.min(1, (ev.clientY - rect.top) / rect.height));

    if (isNegative) {
      if (!segState.posPoints.length) {
        toast('请先左键点击要选中的物体，再右键排除局部', 'info');
        return;
      }
      segState.negPoints = segState.negPoints.concat([{ x: nx, y: ny }]);
    } else {
      segState.posPoints = segState.posPoints.concat([{ x: nx, y: ny }]);
      if (!segState.include.includes(segState.activePointChannel)) {
        segState.include = segState.include.concat([segState.activePointChannel]);
      }
    }

    syncUiOnly();
    segState.busy = true;
    setStatus('busy', 'SAM 3.1 点选自动扩选中...');
    try {
      const pres = await global.SegClient.segPoints(
        segState.docId,
        segState.posPoints,
        segState.negPoints,
        { channel: segState.activePointChannel, useVitmatte: segState.useVitmatte }
      );
      const it = pres && pres.item;
      if (it) {
        segState.lastCoverageText = Number(it.coverage_pct || 0).toFixed(1) + '%';
        setStatus('ready', '点选就绪 ' + it.elapsed_ms + 'ms · ' + segState.activePointChannel + ' (' + segState.lastCoverageText + ')');
      }
      await refreshPreview();
    } catch (err) {
      const msg = err && err.message ? err.message : String(err);
      setStatus('error', '点选失败: ' + msg);
      toast('点选分割失败：' + msg, 'error');
    } finally {
      segState.busy = false;
    }
  }

  async function handleBoxDragCommit(nx1, ny1, nx2, ny2) {
    const x = Math.min(nx1, nx2);
    const y = Math.min(ny1, ny2);
    const width = Math.abs(nx2 - nx1);
    const height = Math.abs(ny2 - ny1);
    if (width < 0.015 || height < 0.015) return;
    if (segState.busy || !segState.docId) return;

    segState.boxSeq += 1;
    const chName = '框选' + segState.boxSeq;
    segState.busy = true;
    setStatus('busy', 'SAM 3.1 拖拽框选吸附中...');
    try {
      const bres = await global.SegClient.segBbox(
        segState.docId,
        chName,
        { x, y, width, height },
        { useVitmatte: segState.useVitmatte }
      );
      if (!segState.include.includes(chName)) {
        segState.include = segState.include.concat([chName]);
      }
      const it = bres && bres.item;
      if (it) {
        segState.lastCoverageText = Number(it.coverage_pct || 0).toFixed(1) + '%';
        setStatus('ready', '框选完成 ' + it.elapsed_ms + 'ms · ' + chName + ' (' + segState.lastCoverageText + ')');
      }
      syncUiOnly();
      await refreshPreview();
    } catch (err) {
      const msg = err && err.message ? err.message : String(err);
      setStatus('error', '框选失败: ' + msg);
      toast('框选失败：' + msg, 'error');
    } finally {
      segState.busy = false;
    }
  }

  async function refreshPreview() {
    if (!segState.docId || !segState.include.length) {
      showBasePreviewOrEmpty();
      return;
    }
    try {
      // 1. Update narrow panel 360px preview
      const resSmall = await global.SegClient.segCompose(
        Object.assign(currentComposeBase(360), { output_mode: 'preview_jpeg' })
      );
      const b64Small = global.PSLiteBridge.arrayBufferToBase64(resSmall.payload.buffer);
      const cov = segState.lastCoverageText ? (' · ' + segState.lastCoverageText) : '';
      showPreviewImage('data:image/jpeg;base64,' + b64Small, currentLabelTitle() + cov + ' · ' + resSmall.elapsedMs + 'ms');

      // 2. If enlarged zoom dialog is open, render crisp 1200px HD overlay!
      if (segState.zoomOpen) {
        const resHd = await global.SegClient.segCompose(
          Object.assign(currentComposeBase(1200), { output_mode: 'preview_jpeg' })
        );
        const b64Hd = global.PSLiteBridge.arrayBufferToBase64(resHd.payload.buffer);
        showZoomImage('data:image/jpeg;base64,' + b64Hd);
      }
    } catch (err) {
      if (global.LiteAPI) {
        global.LiteAPI.sendLog('WARN', 'seg refreshPreview failed', err.message || String(err));
      }
    }
  }

  function schedulePreviewRefresh() {
    if (previewTimer) clearTimeout(previewTimer);
    previewTimer = setTimeout(refreshPreview, 35);
  }

  async function syncUiAndPreview(needQuery) {
    syncUiOnly();
    if (!segState.include.length) {
      showBasePreviewOrEmpty();
      return;
    }
    if (needQuery) {
      await runQueryAndPreview(false);
    } else {
      await refreshPreview();
    }
  }

  async function toggleTerm(term, asExclude) {
    const clean = String(term || '').trim();
    if (!clean) return;
    if (asExclude) {
      segState.include = segState.include.filter((x) => x !== clean);
      if (segState.exclude.includes(clean)) {
        segState.exclude = segState.exclude.filter((x) => x !== clean);
        await syncUiAndPreview(false);
        return;
      }
      segState.exclude = segState.exclude.concat([clean]);
      await syncUiAndPreview(true);
    } else {
      segState.exclude = segState.exclude.filter((x) => x !== clean);
      if (segState.include.includes(clean)) {
        segState.include = segState.include.filter((x) => x !== clean);
        await syncUiAndPreview(false);
        return;
      }
      segState.include = segState.include.concat([clean]);
      await syncUiAndPreview(true);
    }
  }

  async function submitInputTerm(asExclude) {
    const inp = $('seg-input-term');
    if (!inp) return;
    const raw = (inp.value || '').trim();
    if (!raw) {
      toast('请输入道具、背景或穿帮词（如：桌布、圣诞树、电线）', 'error');
      inp.focus();
      return;
    }
    const parts = raw.split(/[,，、;；]+/).map((s) => s.trim()).filter(Boolean);
    inp.value = '';
    for (const p of parts) {
      if (asExclude) {
        segState.include = segState.include.filter((x) => x !== p);
        if (!segState.exclude.includes(p)) segState.exclude = segState.exclude.concat([p]);
      } else {
        segState.exclude = segState.exclude.filter((x) => x !== p);
        if (!segState.include.includes(p)) segState.include = segState.include.concat([p]);
      }
    }
    await syncUiAndPreview(true);
  }

  async function syncCanvasNow(force) {
    if (segState.busy) return;
    segState.busy = true;
    setStatus('busy', '同步 PS 画布中...');
    try {
      const ok = await ensureDocumentPrepared(force);
      if (ok && segState.include.length) {
        segState.busy = false;
        await runQueryAndPreview(force);
        return;
      }
    } catch (err) {
      setStatus('error', '同步失败: ' + (err.message || String(err)));
      toast('同步画布失败：' + (err.message || String(err)), 'error');
    } finally {
      segState.busy = false;
    }
  }

  async function applyAction(action, handoffMode) {
    if (!segState.include.length) {
      toast('请先双击预览图选区，或选择/输入语义词', 'error');
      return;
    }
    if (segState.busy) return;
    segState.busy = true;
    const t0 = Date.now();
    try {
      if (!segState.docId) {
        const ok = await ensureDocumentPrepared(false);
        if (!ok) return;
      }

      const res = await global.SegClient.segCompose(
        Object.assign(currentComposeBase(), {
          output_mode: 'target',
          target_width: segState.origW || undefined,
          target_height: segState.origH || undefined,
          compact: false
        })
      );

      await global.PSLiteBridge.applySegMask(res.payload, res.width, res.height, {
        action,
        labelName: currentLabelTitle(),
        origW: segState.origW,
        origH: segState.origH
      });
      const elapsed = Date.now() - t0;

      if (handoffMode && global.LiteAppHooks) {
        if (typeof global.LiteAppHooks.refreshSelection === 'function') {
          await global.LiteAppHooks.refreshSelection();
        }
        if (handoffMode === 'erase') {
          if (typeof global.LiteAppHooks.selectPreset === 'function') {
            global.LiteAppHooks.selectPreset('erase');
          }
          if (typeof global.LiteAppHooks.switchTab === 'function') {
            global.LiteAppHooks.switchTab('standard');
          }
          toast('已选定「' + currentLabelTitle() + '」→ 切入智能消除 (' + elapsed + 'ms)', 'success');
        } else {
          const hasFlatten = segState.include.some((t) => FLATTEN_TERMS.has(t));
          const hasCloth = segState.include.some((t) => CLOTH_TERMS.has(t));
          if (hasFlatten && typeof global.LiteAppHooks.selectPreset === 'function') {
            global.LiteAppHooks.selectPreset('wrinkle');
            if (typeof global.LiteAppHooks.switchTab === 'function') {
              global.LiteAppHooks.switchTab('standard');
            }
          } else if (hasCloth && typeof global.LiteAppHooks.selectPreset === 'function') {
            global.LiteAppHooks.selectPreset('cloth');
            if (typeof global.LiteAppHooks.switchTab === 'function') {
              global.LiteAppHooks.switchTab('standard');
            }
          } else if (typeof global.LiteAppHooks.switchTab === 'function') {
            global.LiteAppHooks.switchTab('freeform');
          }
          toast('已选定「' + currentLabelTitle() + '」→ 切入 AI 修复 (' + elapsed + 'ms)', 'success');
        }
      } else {
        const names = {
          selection: '已载入选区',
          mask: '已生成图层蒙版',
          curves: '已新建曲线蒙版层'
        };
        toast((names[action] || '已应用') + ' · ' + currentLabelTitle() + ' (' + elapsed + 'ms)', 'success');
      }
    } catch (err) {
      toast('写入 PS 失败：' + (err.message || String(err)), 'error');
    } finally {
      segState.busy = false;
    }
  }

  /**
   * Open standalone enlarged HD selection window (1080x800 in PS UXP via uxpShowModal,
   * or native <dialog>.showModal() in browser preview).
   */
  async function openZoomDialog() {
    if (!segState.docId) {
      await syncCanvasNow(false);
      if (!segState.docId) return;
    }
    const dlg = $('seg-zoom-dialog');
    if (!dlg) return;

    segState.zoomOpen = true;
    syncUiOnly();

    // Load 1200px HD base preview once per doc
    if (!segState.hdBasePreviewDataUrl) {
      try {
        const hdUrl = await global.SegClient.segBasePreviewUrl(segState.docId, 1200);
        if (hdUrl) segState.hdBasePreviewDataUrl = hdUrl;
      } catch (_) {}
    }

    if (segState.include.length) {
      showZoomImage(segState.hdBasePreviewDataUrl || segState.basePreviewDataUrl);
      refreshPreview();
    } else {
      showZoomImage(segState.hdBasePreviewDataUrl || segState.basePreviewDataUrl);
    }

    let exitAction = 'close';
    setTimeout(fitZoomStage, 60);
    setTimeout(fitZoomStage, 220);
    try {
      if (typeof dlg.uxpShowModal === 'function') {
        const res = await dlg.uxpShowModal({
          title: '智能选区 · 高清大图选区 (SAM 3.1)',
          resize: 'both',
          size: { width: 1080, height: 800 }
        });
        if (typeof res === 'string') exitAction = res;
      } else if (typeof dlg.showModal === 'function') {
        exitAction = await new Promise((resolve) => {
          const onClose = () => {
            dlg.removeEventListener('close', onClose);
            resolve(dlg.returnValue || 'close');
          };
          dlg.addEventListener('close', onClose);
          dlg.showModal();
        });
      }
    } finally {
      segState.zoomOpen = false;
      segState.dragStart = null;
      segState.dragCurr = null;
      const rectEl = $('seg-zoom-box-rect');
      if (rectEl) rectEl.classList.add('hidden');
      syncUiOnly();
      if (segState.include.length) refreshPreview();
    }

    // Execute PS write-back AFTER uxpShowModal cleanly closes (zero UXP modal conflict!)
    if (exitAction === 'apply_sel') {
      await applyAction('selection', null);
    } else if (exitAction === 'send_erase') {
      await applyAction('selection', 'erase');
    } else if (exitAction === 'send_repair') {
      await applyAction('selection', 'repair');
    }
  }

  function closeZoomDialog(resultTag) {
    const dlg = $('seg-zoom-dialog');
    if (dlg && typeof dlg.close === 'function') {
      dlg.close(resultTag || 'close');
    }
  }

  function startNewObjectChannel() {
    if (!segState.posPoints.length) {
      toast('当前物体尚未打点，可直接继续点击或框选', 'info');
      return;
    }
    segState.pointSeq += 1;
    segState.activePointChannel = '点选' + segState.pointSeq;
    segState.posPoints = [];
    segState.negPoints = [];
    syncUiOnly();
    setStatus('ready', '已锁定上一物体，请点选「' + segState.activePointChannel + '」');
  }

  function clearAllSelection() {
    segState.include = [];
    segState.exclude = [];
    segState.posPoints = [];
    segState.negPoints = [];
    segState.pointSeq = 1;
    segState.activePointChannel = '点选1';
    segState.boxSeq = 0;
    segState.invert = false;
    segState.lastCoverageText = '';
    syncUiOnly();
    showBasePreviewOrEmpty();
  }

  function onTabActivated() {
    syncUiOnly();
    if (global.PSLiteBridge && global.PSLiteBridge.isUXP) {
      syncCanvasNow(false);
    }
  }

  function bindZoomDialogEvents() {
    const mPt = $('seg-zoom-mode-point');
    const mBx = $('seg-zoom-mode-box');
    if (mPt) mPt.addEventListener('click', () => { segState.zoomTool = 'point'; syncUiOnly(); });
    if (mBx) mBx.addEventListener('click', () => { segState.zoomTool = 'box'; syncUiOnly(); });

    const newObj = $('seg-zoom-new-obj');
    if (newObj) newObj.addEventListener('click', startNewObjectChannel);

    const zInv = $('seg-zoom-invert');
    if (zInv) zInv.addEventListener('click', () => {
      segState.invert = !segState.invert;
      syncUiOnly();
      if (segState.docId && segState.include.length) refreshPreview();
    });

    const zClr = $('seg-zoom-clear');
    if (zClr) zClr.addEventListener('click', clearAllSelection);

    const zFill = $('seg-zoom-fill-holes');
    if (zFill) zFill.addEventListener('change', () => {
      segState.fillHoles = Boolean(zFill.checked);
      syncUiOnly();
      if (segState.docId && segState.include.length) refreshPreview();
    });

    const btnClose = $('seg-zoom-close');
    const btnApply = $('seg-zoom-apply-sel');
    const btnErase = $('seg-zoom-send-erase');
    const btnRepair = $('seg-zoom-send-repair');
    if (btnClose) btnClose.addEventListener('click', () => closeZoomDialog('close'));
    if (btnApply) btnApply.addEventListener('click', () => closeZoomDialog('apply_sel'));
    if (btnErase) btnErase.addEventListener('click', () => closeZoomDialog('send_erase'));
    if (btnRepair) btnRepair.addEventListener('click', () => closeZoomDialog('send_repair'));

    const dlg = $('seg-zoom-dialog');
    const zImg = $('seg-zoom-img');
    const rectEl = $('seg-zoom-box-rect');

    function onDragMove(ev) {
      if (!segState.zoomOpen || !segState.dragStart || segState.zoomTool !== 'box' || !zImg) return;
      const r = zImg.getBoundingClientRect();
      if (!r || r.width <= 0 || r.height <= 0) return;
      const nx = Math.max(0, Math.min(1, (ev.clientX - r.left) / r.width));
      const ny = Math.max(0, Math.min(1, (ev.clientY - r.top) / r.height));
      segState.dragCurr = { x: nx, y: ny };
      if (rectEl) {
        const x0 = Math.min(segState.dragStart.x, nx);
        const y0 = Math.min(segState.dragStart.y, ny);
        const w = Math.abs(nx - segState.dragStart.x);
        const h = Math.abs(ny - segState.dragStart.y);
        rectEl.style.left = (x0 * 100).toFixed(2) + '%';
        rectEl.style.top = (y0 * 100).toFixed(2) + '%';
        rectEl.style.width = (w * 100).toFixed(2) + '%';
        rectEl.style.height = (h * 100).toFixed(2) + '%';
      }
    }

    function onDragEnd() {
      if (!segState.zoomOpen || !segState.dragStart || segState.zoomTool !== 'box') return;
      const st = segState.dragStart;
      const cu = segState.dragCurr || st;
      segState.dragStart = null;
      segState.dragCurr = null;
      if (rectEl) rectEl.classList.add('hidden');
      handleBoxDragCommit(st.x, st.y, cu.x, cu.y);
    }

    if (dlg) {
      dlg.addEventListener('mousemove', onDragMove);
      dlg.addEventListener('mouseup', onDragEnd);
      dlg.addEventListener('resize', () => { if (segState.zoomOpen) fitZoomStage(); });
    }
    window.addEventListener('mousemove', onDragMove);
    window.addEventListener('mouseup', onDragEnd);
    window.addEventListener('resize', () => { if (segState.zoomOpen) fitZoomStage(); });

    if (zImg) {
      zImg.addEventListener('mousedown', (ev) => {
        if (segState.zoomTool !== 'box' || ev.button !== 0) return;
        ev.preventDefault();
        const r = zImg.getBoundingClientRect();
        if (!r || r.width <= 0 || r.height <= 0) return;
        const nx = Math.max(0, Math.min(1, (ev.clientX - r.left) / r.width));
        const ny = Math.max(0, Math.min(1, (ev.clientY - r.top) / r.height));
        segState.dragStart = { x: nx, y: ny };
        segState.dragCurr = { x: nx, y: ny };
        if (rectEl) {
          rectEl.style.left = (nx * 100) + '%';
          rectEl.style.top = (ny * 100) + '%';
          rectEl.style.width = '0%';
          rectEl.style.height = '0%';
          rectEl.classList.remove('hidden');
        }
      });

      zImg.addEventListener('click', (ev) => {
        if (segState.zoomTool !== 'point') return;
        ev.stopPropagation();
        handlePointClickOn(zImg, ev, Boolean(ev.altKey || ev.shiftKey));
      });

      zImg.addEventListener('contextmenu', (ev) => {
        ev.preventDefault();
        ev.stopPropagation();
        if (segState.zoomTool === 'point') {
          handlePointClickOn(zImg, ev, true);
        }
      });
    }
  }

  function bindSegEvents() {
    const refreshBtn = $('seg-btn-refresh');
    if (refreshBtn) refreshBtn.addEventListener('click', () => syncCanvasNow(true));

    const openZoomBtn = $('seg-btn-open-zoom');
    if (openZoomBtn) openZoomBtn.addEventListener('click', (ev) => {
      ev.stopPropagation();
      openZoomDialog();
    });

    const addIncBtn = $('seg-btn-add-inc');
    if (addIncBtn) addIncBtn.addEventListener('click', () => submitInputTerm(false));

    const addExcBtn = $('seg-btn-add-exc');
    if (addExcBtn) addExcBtn.addEventListener('click', () => submitInputTerm(true));

    const termInput = $('seg-input-term');
    if (termInput) {
      termInput.addEventListener('keydown', (ev) => {
        if (ev.key === 'Enter') {
          ev.preventDefault();
          submitInputTerm(Boolean(ev.altKey || ev.shiftKey));
        }
      });
    }

    const invBtn = $('seg-btn-invert');
    if (invBtn) invBtn.addEventListener('click', () => {
      segState.invert = !segState.invert;
      syncUiOnly();
      if (segState.docId && segState.include.length) refreshPreview();
    });

    const clrBtn = $('seg-btn-clear-tags');
    if (clrBtn) clrBtn.addEventListener('click', clearAllSelection);

    const vitChk = $('seg-chk-vitmatte');
    if (vitChk) vitChk.addEventListener('change', () => {
      segState.useVitmatte = Boolean(vitChk.checked);
      if (segState.docId && segState.include.length) {
        runQueryAndPreview(true);
      }
    });

    const fillChk = $('seg-chk-fill-holes');
    if (fillChk) fillChk.addEventListener('change', () => {
      segState.fillHoles = Boolean(fillChk.checked);
      syncUiOnly();
      if (segState.docId && segState.include.length) {
        refreshPreview();
      }
    });

    const sExpand = $('seg-slider-expand');
    if (sExpand) sExpand.addEventListener('input', () => {
      segState.expandPx = parseInt(sExpand.value, 10) || 0;
      const v = $('seg-val-expand');
      if (v) v.textContent = (segState.expandPx > 0 ? '+' : '') + segState.expandPx + 'px';
      if (segState.docId && segState.include.length) schedulePreviewRefresh();
    });

    const sFeather = $('seg-slider-feather');
    if (sFeather) sFeather.addEventListener('input', () => {
      segState.featherPx = parseFloat(sFeather.value) || 0;
      const v = $('seg-val-feather');
      if (v) v.textContent = segState.featherPx + 'px';
      if (segState.docId && segState.include.length) schedulePreviewRefresh();
    });

    const btnSel = $('seg-act-selection');
    const btnMask = $('seg-act-mask');
    const btnCrv = $('seg-act-curves');
    const btnErase = $('seg-act-send-erase');
    const btnRepair = $('seg-act-send-repair');
    if (btnSel) btnSel.addEventListener('click', () => applyAction('selection', null));
    if (btnMask) btnMask.addEventListener('click', () => applyAction('mask', null));
    if (btnCrv) btnCrv.addEventListener('click', () => applyAction('curves', null));
    if (btnErase) btnErase.addEventListener('click', () => applyAction('selection', 'erase'));
    if (btnRepair) btnRepair.addEventListener('click', () => applyAction('selection', 'repair'));

    // Small preview: Double-click opens standalone HD zoom dialog; single click (after 220ms) does quick point-select!
    const previewImg = $('seg-preview-img');
    if (previewImg) {
      previewImg.addEventListener('dblclick', (ev) => {
        ev.preventDefault();
        ev.stopPropagation();
        if (smallClickTimer) {
          clearTimeout(smallClickTimer);
          smallClickTimer = null;
        }
        openZoomDialog();
      });
      previewImg.addEventListener('click', (ev) => {
        ev.stopPropagation();
        const isNeg = Boolean(ev.altKey || ev.shiftKey);
        const snapEv = { clientX: ev.clientX, clientY: ev.clientY };
        if (smallClickTimer) clearTimeout(smallClickTimer);
        smallClickTimer = setTimeout(() => {
          smallClickTimer = null;
          handlePointClickOn(previewImg, snapEv, isNeg);
        }, 220);
      });
      previewImg.addEventListener('contextmenu', (ev) => {
        ev.preventDefault();
        ev.stopPropagation();
        handlePointClickOn(previewImg, ev, true);
      });
    }

    const previewWrap = $('seg-preview-wrap');
    if (previewWrap) {
      previewWrap.addEventListener('dblclick', (ev) => {
        if (ev.target && ev.target.id === 'seg-btn-open-zoom') return;
        ev.preventDefault();
        if (smallClickTimer) {
          clearTimeout(smallClickTimer);
          smallClickTimer = null;
        }
        openZoomDialog();
      });
    }

    const previewEmpty = $('seg-preview-empty');
    if (previewEmpty) {
      previewEmpty.addEventListener('click', () => syncCanvasNow(false));
    }

    bindZoomDialogEvents();
  }

  function initSegPanel() {
    syncUiOnly();
    bindSegEvents();
  }

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', initSegPanel);
  } else {
    initSegPanel();
  }

  global.SegPanel = {
    onTabActivated,
    syncCanvasNow,
    openZoomDialog
  };
})(window);
