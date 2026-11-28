/* Qwen AI Retouch Lite - Main Controller (100% Adobe UXP v5 Compatible) */
(function () {
  const STORAGE_KEY = 'qwen_retouch_lite_state_v1';

  // Forward uncaught UXP errors to Rust gateway (`data/uxp-lite.log`) for direct diagnostics
  if (typeof window !== 'undefined') {
    window.onerror = function (msg, src, line, col) {
      if (window.LiteAPI) {
        window.LiteAPI.sendLog('ERROR', 'window.onerror: ' + msg, (src || '') + ':' + line + ':' + col);
      }
    };
    window.addEventListener('unhandledrejection', function (ev) {
      if (window.LiteAPI) {
        const reason = ev && ev.reason ? (ev.reason.stack || ev.reason.message || String(ev.reason)) : 'unknown';
        window.LiteAPI.sendLog('ERROR', 'unhandledrejection', reason);
      }
    });
  }

  const PRESET_BADGES = {
    erase:   { ch: '除', bg: '#4A2428', fg: '#FF989E' },
    wrinkle: { ch: '平', bg: '#1D3B4D', fg: '#7AD4FF' },
    hair:    { ch: '发', bg: '#372852', fg: '#CFB3FF' },
    cloth:   { ch: '衣', bg: '#1E4235', fg: '#7AEAC0' },
    light:   { ch: '光', bg: '#4A3B1B', fg: '#FFD97D' },
    bg:      { ch: '底', bg: '#1F395C', fg: '#8CC4FF' },
    spark:   { ch: '自', bg: '#3E3622', fg: '#FFE08A' }
  };

  function makePresetBadge(kind, active) {
    const b = PRESET_BADGES[kind] || PRESET_BADGES.spark;
    const bg = active ? '#1473E6' : b.bg;
    const fg = active ? '#FFFFFF' : b.fg;
    return '<div class="preset-tile-icon" style="background-color:' + bg + ';color:' + fg + ';">' + b.ch + '</div>';
  }

  const DEFAULT_PRESETS = [
    {
      id: 'erase',
      name: '智能消除',
      icon: 'erase',
      taskType: 'erase',
      builtin: true,
      template: '{tweak}'
    },
    {
      id: 'wrinkle',
      name: '去背景褶皱',
      icon: 'wrinkle',
      taskType: 'local_edit',
      builtin: true,
      template: '平滑去除选区背景纸的褶皱、折痕与杂物，保持自然棚拍光影过渡与周围墙面材质一致{tweak}'
    },
    {
      id: 'hair',
      name: '发丝补全',
      icon: 'hair',
      taskType: 'local_edit',
      builtin: true,
      template: '自然补全并顺理边缘碎发与发丝轮廓，保持发色质感与背景柔和融合{tweak}'
    },
    {
      id: 'cloth',
      name: '服装平整',
      icon: 'cloth',
      taskType: 'local_edit',
      builtin: true,
      template: '自然抚平衣物褶皱与多余折痕，严格保留布料原始纹理、图案与缝线结构{tweak}'
    },
    {
      id: 'light',
      name: '光影重塑',
      icon: 'light',
      taskType: 'local_edit',
      builtin: true,
      template: '柔和重塑选区人物与环境的棚拍光影层次，保持真实皮肤纹理与自然色调{tweak}'
    },
    {
      id: 'bg',
      name: '智能换底',
      icon: 'bg',
      taskType: 'local_edit',
      builtin: true,
      template: '将背景干净替换为简洁高级的棚拍纯色背景，保留边缘发丝过渡与真实接触阴影{tweak}'
    }
  ];

  const DEFAULT_STATE = {
    stateVersion: 4,
    updatedAt: 0,
    activeTab: 'standard',
    activePresetId: 'erase',
    mode: 'fast',
    eraseStrength: 100,
    consistencyLock: 48,
    featherPx: 8,
    colorRestore: true,
    autoMask: false,
    eraseEngine: 'goohai',
    contextMultiplier: 1.4,
    maxInferSize: 1536,
    fillMaskHoles: false,
    mergeHistory: true,
    smartObject: true,
    hdRestore: true,
    preserveGrain: true,
    presets: DEFAULT_PRESETS.map((p) => Object.assign({}, p))
  };

  let state = loadState();
  let psDocInfo = null;
  let browserTestFile = null;
  let refImage = null;
  let isSubmitting = false;

  const localTaskMeta = new Map();
  let hiddenTaskIds = new Set();
  let lastQueueTasks = [];
  let toastTimer = null;

  const $ = (id) => document.getElementById(id);

  function cloneDefaultState() {
    return Object.assign({}, DEFAULT_STATE, {
      presets: DEFAULT_PRESETS.map((p) => Object.assign({}, p))
    });
  }

  function loadState() {
    try {
      const raw = localStorage.getItem(STORAGE_KEY);
      if (!raw) return cloneDefaultState();
      const parsed = JSON.parse(raw);
      const merged = Object.assign(cloneDefaultState(), parsed);
      // One-time migration to v3: Smart Object ON by default + 1536px 16GB-VRAM sweet spot
      if (!parsed.stateVersion || parsed.stateVersion < 3) {
        merged.autoMask = false;
        merged.smartObject = true;
        if (!parsed.stateVersion || parsed.maxInferSize >= 2560) {
          merged.maxInferSize = 1536;
        }
        merged.stateVersion = 3;
      }
      if (!Array.isArray(merged.presets) || !merged.presets.length) {
        merged.presets = DEFAULT_PRESETS.map((p) => Object.assign({}, p));
      }
      // Sanitize any unrounded floats previously returned by Adobe UXP range sliders
      merged.eraseStrength = Math.max(0, Math.min(100, Math.round(Number(merged.eraseStrength) || 0)));
      merged.consistencyLock = Math.max(0, Math.min(100, Math.round(Number(merged.consistencyLock) || 0)));
      merged.featherPx = Math.max(0, Math.min(50, Math.round(Number(merged.featherPx) || 0)));
      merged.contextMultiplier = Math.max(1.0, Math.min(2.5, Math.round((Number(merged.contextMultiplier) || 1.4) * 10) / 10));
      merged.maxInferSize = Math.max(768, Math.min(2560, Math.round((Number(merged.maxInferSize) || 2560) / 32) * 32));
      return merged;
    } catch (_) {
      return cloneDefaultState();
    }
  }

  let uiSyncPushTimer = null;
  let isApplyingRemoteSync = false;

  function saveState(skipRemotePush) {
    if (!skipRemotePush && !isApplyingRemoteSync) {
      state.updatedAt = Date.now();
    }
    try {
      localStorage.setItem(STORAGE_KEY, JSON.stringify(state));
    } catch (_) {}
    if (!skipRemotePush && !isApplyingRemoteSync && window.LiteAPI && typeof LiteAPI.saveUiSync === 'function') {
      if (uiSyncPushTimer) clearTimeout(uiSyncPushTimer);
      uiSyncPushTimer = setTimeout(() => {
        LiteAPI.saveUiSync(state).then((res) => {
          if (res && res.state && typeof res.state.updatedAt === 'number') {
            state.updatedAt = Math.max(state.updatedAt || 0, res.state.updatedAt);
            try { localStorage.setItem(STORAGE_KEY, JSON.stringify(state)); } catch (_) {}
          }
        }).catch(() => {});
      }, 220);
    }
  }

  function applyRemoteSyncState(remote) {
    if (!remote || typeof remote !== 'object') return;
    isApplyingRemoteSync = true;
    try {
      const merged = Object.assign(cloneDefaultState(), state, remote);
      if (!Array.isArray(merged.presets) || !merged.presets.length) {
        merged.presets = DEFAULT_PRESETS.map((p) => Object.assign({}, p));
      }
      merged.eraseStrength = Math.max(0, Math.min(100, Math.round(Number(merged.eraseStrength) || 0)));
      merged.consistencyLock = Math.max(0, Math.min(100, Math.round(Number(merged.consistencyLock) || 0)));
      merged.featherPx = Math.max(0, Math.min(50, Math.round(Number(merged.featherPx) || 0)));
      merged.contextMultiplier = Math.max(1.0, Math.min(2.5, Math.round((Number(merged.contextMultiplier) || 1.4) * 10) / 10));
      merged.maxInferSize = Math.max(768, Math.min(2560, Math.round((Number(merged.maxInferSize) || 1536) / 32) * 32));
      state = merged;
      try { localStorage.setItem(STORAGE_KEY, JSON.stringify(state)); } catch (_) {}

      renderPresetGrid();
      switchTab(state.activeTab, true);
      $('slider-feather').value = String(state.featherPx);
      $('val-feather').textContent = state.featherPx + 'px';
      $('chk-color-restore').checked = Boolean(state.colorRestore);
      $('chk-auto-mask').checked = Boolean(state.autoMask);
      document.querySelectorAll('[data-mode]').forEach((b) => {
        b.classList.toggle('active', b.getAttribute('data-mode') === state.mode);
      });
      syncDynamicStrengthSlider();
      syncGenerateHint();
      if (!$('view-settings').classList.contains('hidden')) {
        syncSettingsUI();
      }
    } finally {
      isApplyingRemoteSync = false;
    }
  }

  async function pullUiSyncFromServer(pushIfServerEmpty) {
    if (!window.LiteAPI || typeof LiteAPI.getUiSync !== 'function') return;
    try {
      const res = await LiteAPI.getUiSync();
      const remote = res && res.state;
      if (!remote) return;
      const remoteTs = Number(remote.updatedAt) || 0;
      const localTs = Number(state.updatedAt) || 0;
      if (remoteTs > localTs) {
        applyRemoteSyncState(remote);
      } else if (pushIfServerEmpty && remoteTs === 0) {
        saveState(false);
      }
    } catch (_) {}
  }

  function showToast(msg, kind) {
    const el = $('toast');
    el.textContent = msg;
    el.className = 'toast show' + (kind ? ' ' + kind : '');
    if (toastTimer) clearTimeout(toastTimer);
    toastTimer = setTimeout(() => {
      el.classList.remove('show');
    }, kind === 'error' ? 5500 : 2800);
  }

  function getActivePreset() {
    return state.presets.find((p) => p.id === state.activePresetId) || state.presets[0];
  }

  function isCurrentModeErase() {
    if (state.activeTab !== 'standard') return false;
    const p = getActivePreset();
    return p && p.taskType === 'erase';
  }

  // ==================== Rendering ====================

  const PRESET_TIPS = {
    erase: '孤海 40% 绿幕 + 万物移除 LoRA，彻底擦除选区内的路人、支架、杂物并自然补全背景。',
    wrinkle: '平滑抚平背景纸/幕布的褶皱、折痕与杂物，保持棚拍光影过渡与墙面材质一致。',
    hair: '自然补全并顺理边缘碎发与发丝轮廓，保持发色质感与背景柔和融合。',
    cloth: '自然抚平衣物褶皱与多余折痕，严格保留布料原始纹理、图案与缝线结构。',
    light: '柔和重塑选区人物与环境的棚拍光影层次，保持真实皮肤纹理与自然色调。',
    bg: '将背景干净替换为简洁高级的棚拍纯色背景，保留边缘发丝过渡与真实接触阴影。'
  };

  function renderPresetGrid() {
    const grid = $('preset-grid');
    grid.innerHTML = '';
    state.presets.forEach((p) => {
      const tile = document.createElement('div');
      tile.setAttribute('role', 'button');
      tile.setAttribute('tabindex', '0');
      const active = p.id === state.activePresetId;
      tile.className = 'preset-tile' + (active ? ' active' : '');
      tile.setAttribute('aria-pressed', String(active));
      const tipText = PRESET_TIPS[p.id] || ('自定义预设模板：' + (p.template || p.name));
      tile.setAttribute('data-tip', tipText);
      tile.innerHTML =
        makePresetBadge(p.icon, active) +
        '<span class="preset-tile-label">' + escapeHtml(p.name) + '</span>';
      tile.addEventListener('click', () => {
        state.activePresetId = p.id;
        saveState();
        renderPresetGrid();
        syncDynamicStrengthSlider();
        syncGenerateHint();
      });
      grid.appendChild(tile);
    });
  }

  function syncDynamicStrengthSlider() {
    const slider = $('slider-lora-strength');
    const label = $('label-lora-strength');
    const valEl = $('val-lora-strength');
    const row = $('row-lora-strength');
    if (isCurrentModeErase()) {
      label.textContent = '移除强度 (Remove LoRA)';
      slider.value = String(state.eraseStrength);
      valEl.textContent = state.eraseStrength + '%';
      if (row) {
        row.setAttribute('data-tip', '控制「万物移除 Remove LoRA」权重（推荐 100%）。值越高清除越彻底；残留杂物时保持 100%，轻度弱化可降至 75%-85%。');
      }
    } else {
      label.textContent = '一致性锁定 (0偏移约束)';
      slider.value = String(state.consistencyLock);
      valEl.textContent = state.consistencyLock === 0 ? '关闭' : (state.consistencyLock + '%');
      if (row) {
        row.setAttribute('data-tip', '控制「一致性无偏移 LoRA」权重（推荐 48%）。越高越紧贴原图五官/构图与细节；调至 0% 关闭，适合大幅改造型或创意重绘。');
      }
    }
  }

  function syncGenerateHint() {
    const btnText = $('btn-generate-text');
    if (PSLiteBridge.isUXP) {
      btnText.textContent = '生成到新图层';
    } else {
      btnText.textContent = browserTestFile ? '运行 AI 生成' : '选择测试图并生成';
    }
  }

  function switchTab(tab, skipSave) {
    const validTab = (tab === 'freeform' || tab === 'seg') ? tab : 'standard';
    state.activeTab = validTab;
    if (!skipSave) saveState();
    const isStd = validTab === 'standard';
    const isFree = validTab === 'freeform';
    const isSeg = validTab === 'seg';
    $('tab-standard').classList.toggle('active', isStd);
    $('tab-standard').setAttribute('aria-selected', String(isStd));
    $('tab-freeform').classList.toggle('active', isFree);
    $('tab-freeform').setAttribute('aria-selected', String(isFree));
    const tabSeg = $('tab-seg');
    if (tabSeg) {
      tabSeg.classList.toggle('active', isSeg);
      tabSeg.setAttribute('aria-selected', String(isSeg));
    }
    $('panel-standard').classList.toggle('hidden', !isStd);
    $('panel-freeform').classList.toggle('hidden', !isFree);
    const panelSeg = $('panel-seg');
    if (panelSeg) panelSeg.classList.toggle('hidden', !isSeg);
    const sharedCtrl = $('qwen-shared-controls');
    if (sharedCtrl) sharedCtrl.classList.toggle('hidden', isSeg);
    const genBtn = $('btn-generate');
    if (genBtn) genBtn.classList.toggle('hidden', isSeg);
    const queueSec = document.querySelector('.queue-section');
    if (queueSec) queueSec.classList.toggle('hidden', isSeg);
    syncDynamicStrengthSlider();
    if (isSeg && window.SegPanel && typeof window.SegPanel.onTabActivated === 'function') {
      window.SegPanel.onTabActivated();
    }
  }

  function renderRefSlot() {
    if (refImage) {
      $('ref-slot-empty').classList.add('hidden');
      $('ref-slot-filled').classList.remove('hidden');
      $('ref-thumb').src = refImage.dataUrl;
      $('ref-filename').textContent = refImage.name;
      $('ref-dim').textContent = (refImage.width && refImage.height)
        ? (refImage.width + '×' + refImage.height + ' · 参考图')
        : '已加载参考图';
    } else {
      $('ref-slot-empty').classList.remove('hidden');
      $('ref-slot-filled').classList.add('hidden');
      $('ref-thumb').src = '';
    }
  }

  function renderSelectionPill() {
    const pill = $('btn-selection-pill');
    if (PSLiteBridge.isUXP) {
      if (!psDocInfo || !psDocInfo.hasDoc) {
        pill.textContent = 'PS 未打开文档';
        pill.classList.remove('has-sel');
        return;
      }
      if (psDocInfo.hasSelection) {
        pill.textContent = '选区 ' + psDocInfo.selW + '×' + psDocInfo.selH + ' · 局部精修';
        pill.classList.add('has-sel');
      } else {
        pill.textContent = '整图 ' + psDocInfo.width + '×' + psDocInfo.height + ' · 无选区';
        pill.classList.remove('has-sel');
      }
    } else {
      if (browserTestFile) {
        pill.textContent = browserTestFile.name + ' (' + browserTestFile.width + '×' + browserTestFile.height + ')';
        pill.classList.add('has-sel');
      } else {
        pill.textContent = '浏览器预览 · 点此载入测试图';
        pill.classList.remove('has-sel');
      }
    }
  }

  function renderSettingsView() {
    $('input-gateway-url').value = LiteAPI.getBaseUrl();
    $('slider-context').value = String(Math.round(state.contextMultiplier * 10));
    $('val-context').textContent = state.contextMultiplier.toFixed(1) + 'x';
    $('slider-max-infer').value = String(state.maxInferSize);
    $('val-max-infer').textContent = state.maxInferSize + 'px';
    syncInferPresetChips();

    const sw = $('toggle-fill-holes');
    sw.classList.toggle('on', Boolean(state.fillMaskHoles));
    sw.setAttribute('aria-checked', String(Boolean(state.fillMaskHoles)));

    document.querySelectorAll('[data-engine]').forEach((b) => {
      b.classList.toggle('active', b.getAttribute('data-engine') === state.eraseEngine);
    });

    $('chk-merge-history').checked = state.mergeHistory;
    $('chk-smart-object').checked = state.smartObject;
    $('chk-hd-restore').checked = state.hdRestore !== false;
    $('chk-preserve-grain').checked = state.preserveGrain;

    populateTemplateSelect();
  }

  function syncInferPresetChips() {
    document.querySelectorAll('[data-infer-preset]').forEach((chip) => {
      const v = Number(chip.getAttribute('data-infer-preset'));
      chip.classList.toggle('active', v === state.maxInferSize);
    });
  }

  function populateTemplateSelect(selectId) {
    const sel = $('select-template');
    const prev = selectId || sel.value || state.activePresetId;
    sel.innerHTML = '';
    state.presets.forEach((p) => {
      const opt = document.createElement('option');
      opt.value = p.id;
      opt.textContent = p.name + (p.taskType === 'erase' ? ' (绿幕移除)' : '');
      sel.appendChild(opt);
    });
    if (state.presets.some((p) => p.id === prev)) {
      sel.value = prev;
    }
    syncTemplateEditor();
  }

  function syncTemplateEditor() {
    const id = $('select-template').value;
    const preset = state.presets.find((p) => p.id === id);
    if (!preset) return;
    $('textarea-template').value = preset.template || '';
    $('btn-delete-custom-preset').classList.toggle('hidden', Boolean(preset.builtin));
  }

  // ==================== Health & Selection Polling ====================

  async function checkGatewayHealth(showFeedback) {
    const dot = $('status-dot');
    const badge = $('info-conn-badge');
    dot.className = 'status-dot connecting';
    try {
      const res = await LiteAPI.health();
      const online = Boolean(res && res.ok && res.sd_ready);
      dot.className = 'status-dot ' + (online ? 'online' : '');
      dot.title = online ? 'Rust 本地网关与 ComfyUI 已连接' : ('网关在线但推理引擎未就绪: ' + (res.error || ''));
      badge.className = online ? 'pill-online' : 'pill-offline';
      badge.textContent = online ? '在线' : '引擎离线';

      const sd = res.sd_status || {};
      const caps = sd.capabilities || {};
      const unets = caps.available_unets || [];
      const hasTurbo = unets.some((u) => String(u).toLowerCase().includes('turbo'));
      $('info-engine').textContent = hasTurbo
        ? 'Qwen-Image-2.1 Turbo 9步'
        : (res.engine === 'sd_server' ? 'sd-server Qwen 2.1' : 'Qwen-Image-2.1 (Base/6步)');
      const encBase = caps.has_fast_encoder
        ? 'TextEncodeQwenImage21Fast (+50% 单路)'
        : (caps.has_goohai_encoder
          ? 'TextEncodeQwenImage21GH (+40%)'
          : 'Native TextEncodeQwenImage21');
      const flags = [];
      if (caps.has_fast_saver) flags.push('极速直存');
      if (caps.has_vosr2) flags.push('VOSR2高清');
      $('info-encoder').textContent = flags.length ? (encBase + ' · ' + flags.join(' · ')) : encBase;

      const dev = Array.isArray(sd.devices) && sd.devices[0];
      if (dev && dev.vram_total) {
        const totalGb = (dev.vram_total / (1024 * 1024 * 1024)).toFixed(1);
        const usedGb = ((dev.vram_total - (dev.vram_free || 0)) / (1024 * 1024 * 1024)).toFixed(1);
        $('info-vram').textContent = usedGb + ' / ' + totalGb + ' GB';
      } else {
        $('info-vram').textContent = online ? 'ComfyUI 就绪' : '无法获取';
      }

      if (showFeedback) {
        showToast(online ? '网关连接成功，Qwen 2.1 就绪' : ('网关可达但 ComfyUI 未就绪: ' + (res.error || '')), online ? 'success' : 'error');
      }
    } catch (err) {
      dot.className = 'status-dot';
      dot.title = '无法连接 Rust 网关: ' + err.message;
      badge.className = 'pill-offline';
      badge.textContent = '离线';
      $('info-vram').textContent = '连接失败';
      $('info-encoder').textContent = '--';
      if (showFeedback) {
        showToast('连接失败：' + err.message, 'error');
      }
    }
  }

  async function refreshPsSelection() {
    if (!PSLiteBridge.isUXP) {
      renderSelectionPill();
      return;
    }
    try {
      psDocInfo = await PSLiteBridge.inspectActiveDocument();
      renderSelectionPill();
    } catch (_) {}
  }

  // ==================== Submit AI Generation Task ====================

  function buildFinalPrompt() {
    if (state.activeTab === 'freeform') {
      return {
        taskType: 'local_edit',
        taskLabel: summarizeLabel($('textarea-prompt').value.trim() || '自由编辑'),
        prompt: $('textarea-prompt').value.trim()
      };
    }

    const preset = getActivePreset();
    const tweak = $('input-tweak').value.trim();
    const tpl = (preset.template || '').trim();

    let finalPrompt = '';
    if (preset.taskType === 'erase') {
      if (tpl === '{tweak}' || !tpl) {
        finalPrompt = tweak;
      } else {
        finalPrompt = tpl.replace(/\{tweak\}/g, tweak ? ('，' + tweak) : '').trim();
      }
    } else {
      if (tpl.includes('{tweak}')) {
        finalPrompt = tpl.replace(/\{tweak\}/g, tweak ? ('，' + tweak) : '').trim();
      } else {
        finalPrompt = tweak ? (tpl + '，' + tweak) : tpl;
      }
    }

    return {
      taskType: preset.taskType || 'local_edit',
      taskLabel: preset.name,
      prompt: finalPrompt
    };
  }

  function summarizeLabel(text) {
    const clean = text.replace(/\s+/g, ' ').trim();
    return clean.length > 12 ? (clean.slice(0, 12) + '...') : clean;
  }

  async function handleGenerate() {
    if (isSubmitting) return;
    const { taskType, taskLabel, prompt } = buildFinalPrompt();

    if (state.activeTab === 'freeform' && !prompt) {
      showToast('请输入自然语言编辑指令', 'error');
      $('textarea-prompt').focus();
      return;
    }

    isSubmitting = true;
    $('btn-generate').classList.add('disabled');
    $('btn-generate-text').textContent = '读取文档并提交...';

    try {
      let docSnapshot = null;
      if (PSLiteBridge.isUXP) {
        docSnapshot = await PSLiteBridge.captureActiveDocument({
          contextMultiplier: state.contextMultiplier,
          maxInferSize: state.maxInferSize
        });
      } else {
        if (!browserTestFile) {
          browserTestFile = await PSLiteBridge.browserPickImageFile();
          renderSelectionPill();
          syncGenerateHint();
          if (!browserTestFile) {
            return;
          }
        }
        docSnapshot = {
          docId: 'browser-doc',
          docTitle: browserTestFile.name,
          width: browserTestFile.width,
          height: browserTestFile.height,
          buffer: browserTestFile.buffer,
          mime: browserTestFile.mime,
          cropRect: { left: 0, top: 0, width: browserTestFile.width, height: browserTestFile.height },
          preCropped: false,
          colorProfile: null,
          selectionMaskDataUrl: null,
          selectionBounds: null,
          fromPS: false
        };
      }

      const hasSelection = Boolean(docSnapshot.selectionMaskDataUrl);
      if (taskType === 'erase' && !hasSelection && !prompt) {
        throw new Error('智能消除需要 PS 选区：请先框选区域，或输入指令（如去满屏水印）');
      }

      // Fast-path: zero-encode raw RGB/RGBA upload directly from PS `getPixels` (~5ms!)
      let uploadRes;
      if (PSLiteBridge.isUXP && docSnapshot.rawPixels) {
        uploadRes = await LiteAPI.uploadRawPixels(
          docSnapshot.rawPixels,
          docSnapshot.rawWidth,
          docSnapshot.rawHeight,
          docSnapshot.rawComponents
        );
      } else {
        uploadRes = await LiteAPI.uploadImage(
          docSnapshot.buffer,
          docSnapshot.docTitle,
          docSnapshot.mime
        );
      }

      const effectiveTaskType = hasSelection ? taskType : 'fullframe_edit';
      const isErase = effectiveTaskType === 'erase';
      const spec = {
        session_id: uploadRes.session_id,
        photo_name: docSnapshot.docTitle,
        task_label: taskLabel,
        task_type: effectiveTaskType,
        mask_base64: docSnapshot.selectionMaskDataUrl || undefined,
        ref_image_base64: (state.activeTab === 'freeform' && refImage) ? refImage.dataUrl : undefined,
        prompt: prompt || undefined,
        mode: state.mode,
        erase_engine: state.eraseEngine,
        mask_render_mode: isErase
          ? (state.eraseEngine === 'pruna' ? 'red_outline' : 'green_fill')
          : 'none',
        erase_weight: isErase ? Number((state.eraseStrength / 100).toFixed(2)) : undefined,
        enable_consistency_lora: !isErase && state.consistencyLock > 0,
        consistency_weight: !isErase ? Number((state.consistencyLock / 100).toFixed(2)) : 0,
        color_restore_strength: state.colorRestore ? 1.0 : 0.0,
        context_multiplier: state.contextMultiplier,
        max_infer_size: state.maxInferSize,
        feather_px: state.featherPx,
        feather_mode: 'px',
        fill_mask_holes: state.fillMaskHoles,
        preserve_grain: state.preserveGrain,
        enable_hd_restore: state.hdRestore !== false,
        target_output_w: docSnapshot.cropRect ? docSnapshot.cropRect.width : undefined,
        target_output_h: docSnapshot.cropRect ? docSnapshot.cropRect.height : undefined,
        pre_cropped: Boolean(docSnapshot.preCropped)
      };

      const enq = await LiteAPI.enqueueTask(spec);
      const createdId = enq.task_id || (enq.tasks && enq.tasks[0] && enq.tasks[0].id);

      if (createdId) {
        localTaskMeta.set(createdId, {
          docId: docSnapshot.docId,
          docTitle: docSnapshot.docTitle,
          cropRect: docSnapshot.cropRect || null,
          colorProfile: docSnapshot.colorProfile || null,
          hasSelection,
          selectionBounds: docSnapshot.selectionBounds,
          autoMask: state.autoMask,
          featherPx: state.featherPx,
          layerName: 'Qwen AI · ' + taskLabel,
          applyState: 'pending',
          applyMessage: '',
          thumbUrl: null
        });
      }

      const sizeTag = (PSLiteBridge.isUXP && docSnapshot.rawWidth)
        ? (' ' + docSnapshot.rawWidth + '×' + docSnapshot.rawHeight + (hasSelection ? ' 1:1' : ' 整图'))
        : (hasSelection ? '' : '（整图模式）');
      showToast('已加入队列：' + taskLabel + sizeTag, 'success');
      await pollQueueOnce();
    } catch (err) {
      LiteAPI.sendLog('ERROR', 'handleGenerate failed', err && err.message ? err.message : String(err));
      showToast(err.message || '提交任务失败', 'error');
    } finally {
      isSubmitting = false;
      $('btn-generate').classList.remove('disabled');
      syncGenerateHint();
    }
  }

  // ==================== Queue Polling & Auto Write-back ====================

  async function applyTaskToPS(task, options) {
    const opts = options || {};
    let meta = localTaskMeta.get(task.id);
    if (!meta) {
      meta = {
        docId: null,
        docTitle: task.photo_name,
        cropRect: null,
        colorProfile: null,
        hasSelection: false,
        selectionBounds: null,
        autoMask: state.autoMask,
        featherPx: state.featherPx,
        layerName: 'Qwen AI · ' + task.task_label,
        applyState: 'pending',
        applyMessage: '',
        thumbUrl: null
      };
      localTaskMeta.set(task.id, meta);
    }

    meta.applyState = 'applying';
    renderQueue(lastQueueTasks);

    try {
      let res;
      if (PSLiteBridge.isUXP) {
        const targetW = meta.cropRect ? meta.cropRect.width : 0;
        const targetH = meta.cropRect ? meta.cropRect.height : 0;
        const rawPatch = await LiteAPI.exportRawPatch(task.session_id, 'patch', targetW, targetH);
        res = await PSLiteBridge.writeRawPatchToPS(rawPatch, {
          layerName: meta.layerName,
          targetDocId: meta.docId,
          switchToOriginalDoc: Boolean(opts.switchToOriginalDoc),
          cropRect: meta.cropRect,
          colorProfile: meta.colorProfile,
          hasSelection: Boolean(meta.hasSelection),
          autoMask: Boolean(meta.autoMask),
          mergeHistory: state.mergeHistory,
          smartObject: state.smartObject
        });
      } else {
        const pngBuffer = await LiteAPI.exportResultBuffer(task.session_id, 'png');
        res = await PSLiteBridge.writeResultToPS(pngBuffer, {
          layerName: meta.layerName,
          downloadOnBrowser: Boolean(opts.downloadOnBrowser)
        });
      }

      if (res.status === 'doc_mismatch') {
        meta.applyState = 'doc_mismatch';
        meta.applyMessage = res.reason || '待贴回原文档';
        showToast('「' + task.task_label + '」已完成，等待贴回原文档', '');
      } else {
        meta.applyState = 'applied';
        meta.applyMessage = PSLiteBridge.isUXP ? '已贴回图层' : '生成完成（可下载）';
        if (opts.manual) {
          showToast(PSLiteBridge.isUXP ? ('已贴回新图层：' + task.task_label) : ('已导出 PNG：' + task.task_label), 'success');
        }
      }
    } catch (err) {
      LiteAPI.sendLog('ERROR', 'applyTaskToPS failed', err && err.message ? err.message : String(err));
      meta.applyState = 'doc_mismatch';
      meta.applyMessage = err.message || '贴回失败，请重试';
      showToast('贴回图层失败：' + err.message, 'error');
    }

    renderQueue(lastQueueTasks);
  }

  async function pollQueueOnce() {
    try {
      const res = await LiteAPI.getQueue();
      const tasks = Array.isArray(res.tasks) ? res.tasks : [];
      lastQueueTasks = tasks;

      for (const t of tasks) {
        if (t.status !== 'completed') continue;
        const meta = localTaskMeta.get(t.id);
        if (meta && !meta.thumbUrl) {
          meta.thumbUrl = LiteAPI.proxyUrl(t.session_id);
        }
        if (meta && meta.applyState === 'pending') {
          meta.applyState = 'applying';
          applyTaskToPS(t, { switchToOriginalDoc: false, downloadOnBrowser: false });
        }
      }

      renderQueue(tasks);
    } catch (_) {}
  }

  function renderQueue(tasks) {
    const visible = tasks.filter((t) => !hiddenTaskIds.has(t.id));
    $('queue-title').textContent = '任务队列 (' + visible.length + ')';
    const list = $('queue-list');

    if (!visible.length) {
      if (!list.querySelector('.queue-empty')) {
        list.innerHTML = '<div class="queue-empty"><span>在 PS 中框选区域，或直接输入指令</span><span>点击「生成到新图层」开始异步推理</span></div>';
      }
      return;
    }

    const emptyEl = list.querySelector('.queue-empty');
    if (emptyEl) emptyEl.remove();

    // Reconcile cards in-place by task id so completed cards keep their <img> DOM node (zero /api/proxy re-fetching!)
    const existingById = new Map();
    const existingCards = list.querySelectorAll('.queue-card[data-task-id]');
    for (let i = 0; i < existingCards.length; i++) {
      const el = existingCards[i];
      existingById.set(el.getAttribute('data-task-id'), el);
    }
    const visibleIds = new Set(visible.map((t) => String(t.id)));
    existingById.forEach((el, id) => {
      if (!visibleIds.has(id)) {
        el.remove();
        existingById.delete(id);
      }
    });

    visible.forEach((t, idx) => {
      const tid = String(t.id);
      const meta = localTaskMeta.get(t.id);
      let card = existingById.get(tid);

      if (t.status === 'queued' || t.status === 'running') {
        const pct = Math.max(5, Math.min(99, Math.round((t.progress || 0) * 100)));
        const elapsedSec = t.created_at_ms
          ? Math.max(0, Math.floor((Date.now() - t.created_at_ms) / 1000))
          : 0;
        let stageText = t.stage || (t.status === 'queued' ? '排队等待中...' : 'ComfyUI 执行中...');
        if (t.step !== null && t.step !== undefined && t.total_steps) {
          if (!stageText.includes('/')) {
            stageText = '采样推理 ' + t.step + '/' + t.total_steps + ' 步';
          }
        }
        const stageLine = stageText + (elapsedSec > 0 ? (' · ' + elapsedSec + 's') : '');

        if (card && card.getAttribute('data-kind') === 'active') {
          const pctEl = card.querySelector('.queue-pct');
          const stageEl = card.querySelector('.queue-stage');
          const fillEl = card.querySelector('.progress-fill');
          if (pctEl) pctEl.textContent = pct + '%';
          if (stageEl) {
            stageEl.textContent = stageLine;
            stageEl.setAttribute('title', stageLine);
          }
          if (fillEl) fillEl.style.width = pct + '%';
        } else {
          if (!card) {
            card = document.createElement('div');
            card.className = 'queue-card';
            card.setAttribute('data-task-id', tid);
          }
          card.setAttribute('data-kind', 'active');
          card.setAttribute('data-sig', '');
          const thumbHtml = (meta && meta.thumbUrl)
            ? '<img src="' + escapeAttr(meta.thumbUrl) + '" alt="">'
            : '<span class="queue-ai-badge mono">AI</span>';
          card.innerHTML =
            '<div class="queue-thumb-box">' + thumbHtml + '</div>' +
            '<div class="queue-info">' +
              '<div class="queue-row-top">' +
                '<span class="queue-name">' + escapeHtml(t.task_label) + '</span>' +
                '<span class="queue-pct mono">' + pct + '%</span>' +
              '</div>' +
              '<div class="queue-stage" title="' + escapeAttr(stageLine) + '">' + escapeHtml(stageLine) + '</div>' +
              '<div class="progress-track"><div class="progress-fill" style="width:' + pct + '%"></div></div>' +
            '</div>' +
            '<div class="queue-actions">' +
              '<div role="button" tabindex="0" class="q-mini-btn danger btn-q-cancel" data-tip="取消当前排队或推理中的任务">取消</div>' +
            '</div>';
          card.querySelector('.btn-q-cancel').addEventListener('click', async () => {
            try {
              await LiteAPI.cancelTask(t.id);
              showToast('已取消任务', '');
              pollQueueOnce();
            } catch (e) {
              showToast(e.message, 'error');
            }
          });
        }
      } else if (t.status === 'completed') {
        const isMismatch = meta && meta.applyState === 'doc_mismatch';
        const isApplying = meta && meta.applyState === 'applying';
        const applyStateKey = (meta && meta.applyState) || 'done';
        const applyMsgKey = (meta && meta.applyMessage) || '';
        const sig = 'completed|' + (t.updated_at_ms || 0) + '|' + applyStateKey + '|' + applyMsgKey;

        if (!card || card.getAttribute('data-sig') !== sig) {
          if (!card) {
            card = document.createElement('div');
            card.className = 'queue-card';
            card.setAttribute('data-task-id', tid);
          }
          card.setAttribute('data-kind', 'completed');
          card.setAttribute('data-sig', sig);
          const thumbUrl = (meta && meta.thumbUrl) || LiteAPI.proxyUrl(t.session_id);
          const thumbHtml = '<img src="' + escapeAttr(thumbUrl) + '" alt="">';
          const statusHtml = isMismatch
            ? '<span class="badge-warn" title="' + escapeAttr(meta.applyMessage) + '">待贴回原文档</span>'
            : (isApplying
              ? '<span class="badge-done">正在写入图层...</span>'
              : '<span class="badge-done">' + escapeHtml((meta && meta.applyMessage) || '已贴回图层') + '</span>');

          const rightHtml = isMismatch
            ? '<div role="button" tabindex="0" class="q-mini-btn btn-q-reattach" data-tip="自动切换回原 PS 文档并贴回结果图层">贴回</div>'
            : '<div class="queue-actions">' +
                '<div role="button" tabindex="0" class="q-mini-btn btn-q-reapply" data-tip="' + (PSLiteBridge.isUXP ? '将该任务结果再次贴回为一个新图层' : '下载生成的 PNG 结果图') + '">' + (PSLiteBridge.isUXP ? '重贴' : '下载') + '</div>' +
                '<div role="button" tabindex="0" class="q-mini-btn close-x btn-q-del" data-tip="从当前列表移除此条记录">×</div>' +
              '</div>';

          card.innerHTML =
            '<div class="queue-thumb-box">' + thumbHtml + '</div>' +
            '<div class="queue-info">' +
              '<span class="queue-name">' + escapeHtml(t.task_label) + '</span>' +
              statusHtml +
            '</div>' +
            rightHtml;

          const reattachBtn = card.querySelector('.btn-q-reattach');
          if (reattachBtn) {
            reattachBtn.addEventListener('click', () => {
              applyTaskToPS(t, { switchToOriginalDoc: true, manual: true, downloadOnBrowser: true });
            });
          }
          const reapplyBtn = card.querySelector('.btn-q-reapply');
          if (reapplyBtn) {
            reapplyBtn.addEventListener('click', () => {
              applyTaskToPS(t, { switchToOriginalDoc: false, manual: true, downloadOnBrowser: true });
            });
          }
          const delBtn = card.querySelector('.btn-q-del');
          if (delBtn) {
            delBtn.addEventListener('click', () => {
              hiddenTaskIds.add(t.id);
              renderQueue(lastQueueTasks);
            });
          }
        }
      } else {
        const errMsg = t.status === 'cancelled' ? '已取消' : (t.error || '执行失败');
        const sig = t.status + '|' + errMsg;
        if (!card || card.getAttribute('data-sig') !== sig) {
          if (!card) {
            card = document.createElement('div');
            card.className = 'queue-card';
            card.setAttribute('data-task-id', tid);
          }
          card.setAttribute('data-kind', 'error');
          card.setAttribute('data-sig', sig);
          const thumbHtml = '<span class="queue-ai-badge mono">AI</span>';
          card.innerHTML =
            '<div class="queue-thumb-box">' + thumbHtml + '</div>' +
            '<div class="queue-info">' +
              '<span class="queue-name">' + escapeHtml(t.task_label) + '</span>' +
              '<span class="badge-err" title="' + escapeAttr(errMsg) + '">' + escapeHtml(errMsg) + '</span>' +
            '</div>' +
            '<div class="queue-actions">' +
              '<div role="button" tabindex="0" class="q-mini-btn btn-q-retry" data-tip="重新提交该任务到队列">重试</div>' +
              '<div role="button" tabindex="0" class="q-mini-btn close-x btn-q-del" data-tip="从当前列表移除此条记录">×</div>' +
            '</div>';
          card.querySelector('.btn-q-retry').addEventListener('click', async () => {
            try {
              if (meta) meta.applyState = 'pending';
              await LiteAPI.retryTask(t.id);
              showToast('已重新入队', 'success');
              pollQueueOnce();
            } catch (e) {
              showToast(e.message, 'error');
            }
          });
          card.querySelector('.btn-q-del').addEventListener('click', () => {
            hiddenTaskIds.add(t.id);
            renderQueue(lastQueueTasks);
          });
        }
      }

      if (list.children[idx] !== card) {
        list.insertBefore(card, list.children[idx] || null);
      }
    });
  }

  // ==================== Helpers ====================

  function escapeHtml(s) {
    return String(s || '')
      .replace(/&/g, '&amp;')
      .replace(/</g, '&lt;')
      .replace(/>/g, '&gt;')
      .replace(/"/g, '&quot;');
  }

  function escapeAttr(s) {
    return escapeHtml(s).replace(/'/g, '&#39;');
  }

  function bindCheckTextToggle() {
    document.querySelectorAll('.check-item').forEach((wrap) => {
      const cb = wrap.querySelector('input[type="checkbox"]');
      const txt = wrap.querySelector('.check-text');
      if (cb && txt) {
        txt.addEventListener('click', () => {
          cb.checked = !cb.checked;
          cb.dispatchEvent(new Event('change'));
        });
      }
    });
  }

  function initTooltips() {
    const tipEl = $('uxp-tooltip');
    if (!tipEl) return;

    // Auto-populate hover previews on quick prompt pills
    document.querySelectorAll('.quick-pill').forEach((pill) => {
      const phrase = pill.getAttribute('data-pill');
      if (phrase && !pill.getAttribute('data-tip')) {
        pill.setAttribute('data-tip', '点击追加指令：「' + phrase + '」');
      }
    });

    let activeAnchor = null;
    let showTimer = null;

    function hideTip() {
      if (showTimer) {
        clearTimeout(showTimer);
        showTimer = null;
      }
      activeAnchor = null;
      tipEl.classList.remove('show');
    }

    function positionAndShow(anchor) {
      const text = anchor.getAttribute('data-tip');
      if (!text) return;
      tipEl.textContent = text;
      tipEl.style.top = '-9999px';
      tipEl.classList.add('show');

      const rect = anchor.getBoundingClientRect();
      const tipRect = tipEl.getBoundingClientRect();
      const vh = window.innerHeight || document.documentElement.clientHeight || 800;
      const tipH = tipRect.height || 44;

      // Prefer placing below in upper half, above in lower half, clamped safely inside viewport
      let top;
      if (rect.bottom + 6 + tipH <= vh - 8) {
        top = rect.bottom + 6;
      } else if (rect.top - 6 - tipH >= 8) {
        top = rect.top - 6 - tipH;
      } else {
        top = Math.max(8, Math.min(vh - tipH - 8, rect.top + 4));
      }
      tipEl.style.top = Math.round(top) + 'px';
    }

    document.addEventListener('mouseover', (e) => {
      const target = e.target && e.target.closest ? e.target.closest('[data-tip]') : null;
      if (!target) {
        hideTip();
        return;
      }
      if (target === activeAnchor) return;
      hideTip();
      activeAnchor = target;
      showTimer = setTimeout(() => {
        if (activeAnchor === target) {
          positionAndShow(target);
        }
      }, 220);
    });

    document.addEventListener('mouseout', (e) => {
      if (!activeAnchor) return;
      const related = e.relatedTarget;
      if (related && activeAnchor.contains && activeAnchor.contains(related)) {
        return;
      }
      const nextTip = related && related.closest ? related.closest('[data-tip]') : null;
      if (nextTip !== activeAnchor) {
        hideTip();
      }
    });

    document.addEventListener('mousedown', hideTip, true);
    document.addEventListener('keydown', hideTip, true);
    document.addEventListener('scroll', hideTip, true);
  }

  // ==================== Event Wiring ====================

  function bindEvents() {
    bindCheckTextToggle();

    $('btn-selection-pill').addEventListener('click', async () => {
      if (PSLiteBridge.isUXP) {
        await refreshPsSelection();
        showToast('已刷新当前文档选区状态', '');
      } else {
        const picked = await PSLiteBridge.browserPickImageFile();
        if (picked) {
          browserTestFile = picked;
          renderSelectionPill();
          syncGenerateHint();
          showToast('已载入测试图：' + picked.name, 'success');
        }
      }
    });

    $('btn-refresh-sel').addEventListener('click', async () => {
      await Promise.all([refreshPsSelection(), checkGatewayHealth(false)]);
      showToast('状态已刷新', '');
    });

    $('btn-open-settings').addEventListener('click', () => {
      renderSettingsView();
      $('view-main').classList.add('hidden');
      $('view-settings').classList.remove('hidden');
      checkGatewayHealth(false);
    });

    $('btn-settings-back').addEventListener('click', () => {
      $('view-settings').classList.add('hidden');
      $('view-main').classList.remove('hidden');
    });

    $('tab-standard').addEventListener('click', () => switchTab('standard'));
    $('tab-freeform').addEventListener('click', () => switchTab('freeform'));
    const tabSeg = $('tab-seg');
    if (tabSeg) tabSeg.addEventListener('click', () => switchTab('seg'));

    const clearPromptBtn = $('btn-clear-prompt');
    if (clearPromptBtn) {
      clearPromptBtn.addEventListener('click', () => {
        const ta = $('textarea-prompt');
        if (ta) {
          ta.value = '';
          ta.focus();
        }
      });
    }

    document.querySelectorAll('.quick-pill').forEach((btn) => {
      btn.addEventListener('click', () => {
        const text = btn.getAttribute('data-pill') || btn.textContent.trim();
        const ta = $('textarea-prompt');
        const cur = ta.value.trim();
        ta.value = cur ? (cur + '，' + text) : text;
        if (text.includes('黑白照片')) {
          state.colorRestore = false;
          $('chk-color-restore').checked = false;
          saveState();
          showToast('已自动关闭「颜色还原」以免上色变灰', '');
        }
        ta.focus();
      });
    });

    $('btn-ref-upload').addEventListener('click', async () => {
      try {
        const picked = await PSLiteBridge.pickReferenceImage();
        if (picked) {
          refImage = picked;
          renderRefSlot();
          showToast('已加载参考图：' + picked.name, 'success');
        }
      } catch (e) {
        showToast('加载参考图失败：' + e.message, 'error');
      }
    });

    $('btn-ref-layer').addEventListener('click', async () => {
      try {
        const picked = await PSLiteBridge.captureActiveLayerAsRef();
        if (picked) {
          refImage = picked;
          renderRefSlot();
          const msHint = picked.elapsedMs ? (' (' + picked.elapsedMs + 'ms)') : '';
          showToast('已提取当前图层：' + picked.width + '×' + picked.height + msHint, 'success');
        }
      } catch (e) {
        showToast('提取失败：' + e.message, 'error');
      }
    });

    $('btn-ref-clear').addEventListener('click', () => {
      refImage = null;
      renderRefSlot();
      showToast('已清除参考图', '');
    });

    $('slider-lora-strength').addEventListener('input', (e) => {
      const v = Math.max(0, Math.min(100, Math.round(Number(e.target.value) || 0)));
      if (isCurrentModeErase()) {
        state.eraseStrength = v;
        $('val-lora-strength').textContent = v + '%';
      } else {
        state.consistencyLock = v;
        $('val-lora-strength').textContent = v === 0 ? '关闭' : (v + '%');
      }
      saveState();
    });

    $('slider-feather').addEventListener('input', (e) => {
      const v = Math.max(0, Math.min(50, Math.round(Number(e.target.value) || 0)));
      state.featherPx = v;
      $('val-feather').textContent = v + 'px';
      saveState();
    });

    document.querySelectorAll('[data-mode]').forEach((btn) => {
      btn.addEventListener('click', () => {
        state.mode = btn.getAttribute('data-mode');
        saveState();
        document.querySelectorAll('[data-mode]').forEach((b) => {
          b.classList.toggle('active', b.getAttribute('data-mode') === state.mode);
        });
      });
    });

    $('chk-color-restore').addEventListener('change', (e) => {
      state.colorRestore = e.target.checked;
      saveState();
    });

    $('chk-auto-mask').addEventListener('change', (e) => {
      state.autoMask = e.target.checked;
      saveState();
    });

    $('btn-generate').addEventListener('click', handleGenerate);
    document.addEventListener('keydown', (e) => {
      if (e.altKey && (e.code === 'KeyG' || e.key === 'g' || e.key === 'G')) {
        e.preventDefault();
        if (!$('view-main').classList.contains('hidden')) {
          handleGenerate();
        }
      }
    });

    $('btn-clear-queue').addEventListener('click', async () => {
      try {
        await LiteAPI.clearQueue();
        hiddenTaskIds.clear();
        await pollQueueOnce();
        showToast('已清空已完成的任务记录', '');
      } catch (e) {
        showToast(e.message, 'error');
      }
    });

    // Settings interactions
    $('btn-test-conn').addEventListener('click', () => {
      LiteAPI.setBaseUrl($('input-gateway-url').value);
      checkGatewayHealth(true);
    });

    document.querySelectorAll('[data-engine]').forEach((btn) => {
      btn.addEventListener('click', () => {
        state.eraseEngine = btn.getAttribute('data-engine');
        document.querySelectorAll('[data-engine]').forEach((b) => {
          b.classList.toggle('active', b.getAttribute('data-engine') === state.eraseEngine);
        });
      });
    });

    $('slider-context').addEventListener('input', (e) => {
      const tenths = Math.max(10, Math.min(25, Math.round(Number(e.target.value) || 14)));
      state.contextMultiplier = tenths / 10;
      $('val-context').textContent = state.contextMultiplier.toFixed(1) + 'x';
    });

    $('slider-max-infer').addEventListener('input', (e) => {
      const snapped = Math.max(768, Math.min(2560, Math.round((Number(e.target.value) || 2560) / 32) * 32));
      state.maxInferSize = snapped;
      $('val-max-infer').textContent = snapped + 'px';
      syncInferPresetChips();
    });

    $('slider-max-infer').addEventListener('change', (e) => {
      e.target.value = String(state.maxInferSize);
    });

    document.querySelectorAll('[data-infer-preset]').forEach((chip) => {
      chip.addEventListener('click', () => {
        const v = Number(chip.getAttribute('data-infer-preset'));
        state.maxInferSize = v;
        $('slider-max-infer').value = String(v);
        $('val-max-infer').textContent = v + 'px';
        syncInferPresetChips();
      });
    });

    $('toggle-fill-holes').addEventListener('click', () => {
      state.fillMaskHoles = !state.fillMaskHoles;
      $('toggle-fill-holes').classList.toggle('on', state.fillMaskHoles);
      $('toggle-fill-holes').setAttribute('aria-checked', String(state.fillMaskHoles));
    });

    $('select-template').addEventListener('change', syncTemplateEditor);
    $('textarea-template').addEventListener('input', (e) => {
      const id = $('select-template').value;
      const preset = state.presets.find((p) => p.id === id);
      if (preset) {
        preset.template = e.target.value;
        saveState();
      }
    });

    $('btn-reset-template').addEventListener('click', () => {
      const id = $('select-template').value;
      const def = DEFAULT_PRESETS.find((p) => p.id === id);
      const cur = state.presets.find((p) => p.id === id);
      if (def && cur) {
        cur.template = def.template;
        $('textarea-template').value = def.template;
        saveState();
        showToast('已恢复默认模板', '');
      }
    });

    $('btn-add-preset-toggle').addEventListener('click', () => {
      $('new-preset-row').classList.remove('hidden');
      $('input-new-preset-name').focus();
    });

    $('btn-cancel-add-preset').addEventListener('click', () => {
      $('new-preset-row').classList.add('hidden');
      $('input-new-preset-name').value = '';
    });

    $('btn-confirm-add-preset').addEventListener('click', () => {
      const name = $('input-new-preset-name').value.trim();
      if (!name) return;
      const id = 'custom_' + Date.now();
      state.presets.push({
        id,
        name,
        icon: 'spark',
        taskType: 'local_edit',
        builtin: false,
        template: '针对「' + name + '」执行商业人像棚拍级精修，保持原始肤质纹理与自然光影一致{tweak}'
      });
      saveState();
      renderPresetGrid();
      populateTemplateSelect(id);
      $('input-new-preset-name').value = '';
      $('new-preset-row').classList.add('hidden');
      showToast('已新增预设：' + name, 'success');
    });

    $('btn-delete-custom-preset').addEventListener('click', () => {
      const id = $('select-template').value;
      const idx = state.presets.findIndex((p) => p.id === id && !p.builtin);
      if (idx === -1) return;
      const removed = state.presets.splice(idx, 1)[0];
      if (state.activePresetId === id) {
        state.activePresetId = state.presets[0].id;
      }
      saveState();
      renderPresetGrid();
      populateTemplateSelect(state.activePresetId);
      showToast('已删除自定义预设：' + removed.name, '');
    });

    $('btn-save-settings').addEventListener('click', () => {
      LiteAPI.setBaseUrl($('input-gateway-url').value);
      state.mergeHistory = $('chk-merge-history').checked;
      state.smartObject = $('chk-smart-object').checked;
      state.hdRestore = $('chk-hd-restore').checked;
      state.preserveGrain = $('chk-preserve-grain').checked;
      saveState();
      $('view-settings').classList.add('hidden');
      $('view-main').classList.remove('hidden');
      checkGatewayHealth(false);
      showToast('设置已保存并生效', 'success');
    });
  }

  // ==================== Init ====================

  function init() {
    if (!PSLiteBridge.isUXP) {
      document.body.classList.add('browser-preview');
    }

    renderPresetGrid();
    switchTab(state.activeTab, true);
    $('slider-feather').value = String(state.featherPx);
    $('val-feather').textContent = state.featherPx + 'px';
    $('chk-color-restore').checked = state.colorRestore;
    $('chk-auto-mask').checked = state.autoMask;
    document.querySelectorAll('[data-mode]').forEach((b) => {
      b.classList.toggle('active', b.getAttribute('data-mode') === state.mode);
    });
    syncDynamicStrengthSlider();
    syncGenerateHint();
    renderRefSlot();
    renderSelectionPill();

    bindEvents();
    initTooltips();
    checkGatewayHealth(false);
    pullUiSyncFromServer(true);
    refreshPsSelection();
    pollQueueOnce();

    window.LiteAppHooks = {
      switchTab,
      selectPreset: (id) => {
        state.activePresetId = id;
        saveState();
        renderPresetGrid();
        syncDynamicStrengthSlider();
      },
      refreshSelection: refreshPsSelection,
      showToast
    };

    LiteAPI.sendLog('INFO', 'ps-uxp-lite initialized', 'isUXP=' + PSLiteBridge.isUXP);

    // Adaptive queue polling: 180ms while ComfyUI is actively running (instant finish pickup), 1800ms idle
    async function queuePollLoop() {
      await pollQueueOnce();
      const hasActive = lastQueueTasks.some((t) => t.status === 'queued' || t.status === 'running');
      setTimeout(queuePollLoop, hasActive ? 180 : 1800);
    }
    setTimeout(queuePollLoop, 600);

    // Lightweight background multi-client UI sync (syncs presets/sliders edited in Web UI)
    setInterval(() => {
      if ($('view-settings').classList.contains('hidden')) {
        pullUiSyncFromServer(false);
      }
    }, 3500);

    if (PSLiteBridge.isUXP) {
      setInterval(refreshPsSelection, 1500);
    }
  }

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', init);
  } else {
    init();
  }
})();
