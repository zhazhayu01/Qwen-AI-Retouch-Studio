(() => {
  const STORAGE_KEY = "qwen_retouch_lite_state_v1";

  const PRESET_BADGES = {
    erase: { ch: "除", bg: "#4A2428", fg: "#FF989E" },
    wrinkle: { ch: "平", bg: "#1D3B4D", fg: "#7AD4FF" },
    hair: { ch: "发", bg: "#372852", fg: "#CFB3FF" },
    cloth: { ch: "衣", bg: "#1E4235", fg: "#7AEAC0" },
    light: { ch: "光", bg: "#4A3B1B", fg: "#FFD97D" },
    bg: { ch: "底", bg: "#1F395C", fg: "#8CC4FF" },
    spark: { ch: "自", bg: "#3E3622", fg: "#FFE08A" },
  };

  const PRESET_TIPS = {
    erase: "孤海 40% 绿幕 + 万物移除 LoRA，彻底擦除选区内的路人、支架、杂物并自然补全背景。",
    wrinkle: "平滑抚平背景纸/幕布的褶皱、折痕与杂物，保持棚拍光影过渡与墙面材质一致。",
    hair: "自然补全并顺理边缘碎发与发丝轮廓，保持发色质感与背景柔和融合。",
    cloth: "自然抚平衣物褶皱与多余折痕，严格保留布料原始纹理、图案与缝线结构。",
    light: "柔和重塑选区人物与环境的棚拍光影层次，保持真实皮肤纹理与自然色调。",
    bg: "将背景干净替换为简洁高级的棚拍纯色背景，保留边缘发丝过渡与真实接触阴影。",
  };

  const DEFAULT_PRESETS = [
    {
      id: "erase",
      name: "智能消除",
      icon: "erase",
      taskType: "erase",
      builtin: true,
      template: "{tweak}",
    },
    {
      id: "wrinkle",
      name: "去背景褶皱",
      icon: "wrinkle",
      taskType: "local_edit",
      builtin: true,
      template: "平滑去除选区背景纸的褶皱、折痕与杂物，保持自然棚拍光影过渡与周围墙面材质一致{tweak}",
    },
    {
      id: "hair",
      name: "发丝补全",
      icon: "hair",
      taskType: "local_edit",
      builtin: true,
      template: "自然补全并顺理边缘碎发与发丝轮廓，保持发色质感与背景柔和融合{tweak}",
    },
    {
      id: "cloth",
      name: "服装平整",
      icon: "cloth",
      taskType: "local_edit",
      builtin: true,
      template: "自然抚平衣物褶皱与多余折痕，严格保留布料原始纹理、图案与缝线结构{tweak}",
    },
    {
      id: "light",
      name: "光影重塑",
      icon: "light",
      taskType: "local_edit",
      builtin: true,
      template: "柔和重塑选区人物与环境的棚拍光影层次，保持真实皮肤纹理与自然色调{tweak}",
    },
    {
      id: "bg",
      name: "智能换底",
      icon: "bg",
      taskType: "local_edit",
      builtin: true,
      template: "将背景干净替换为简洁高级的棚拍纯色背景，保留边缘发丝过渡与真实接触阴影{tweak}",
    },
  ];

  const DEFAULT_UI_STATE = {
    stateVersion: 4,
    updatedAt: 0,
    activeTab: "standard",
    activePresetId: "erase",
    mode: "fast",
    eraseStrength: 100,
    consistencyLock: 48,
    featherPx: 8,
    colorRestore: true,
    autoMask: false,
    eraseEngine: "goohai",
    contextMultiplier: 1.4,
    maxInferSize: 1536,
    fillMaskHoles: false,
    hdRestore: true,
    mergeHistory: true,
    smartObject: true,
    preserveGrain: true,
    presets: DEFAULT_PRESETS.map((p) => ({ ...p })),
  };

  function cloneDefaultUiState() {
    return {
      ...DEFAULT_UI_STATE,
      presets: DEFAULT_PRESETS.map((p) => ({ ...p })),
    };
  }

  function sanitizeUiState(raw) {
    const merged = { ...cloneDefaultUiState(), ...(raw || {}) };
    if (!Array.isArray(merged.presets) || !merged.presets.length) {
      merged.presets = DEFAULT_PRESETS.map((p) => ({ ...p }));
    }
    merged.activeTab = (merged.activeTab === "freeform" || merged.activeTab === "seg") ? merged.activeTab : "standard";
    merged.mode = merged.mode === "precision" ? "precision" : "fast";
    merged.eraseEngine = merged.eraseEngine === "pruna" ? "pruna" : "goohai";
    merged.eraseStrength = clamp(Math.round(Number(merged.eraseStrength) || 0), 0, 100);
    merged.consistencyLock = clamp(Math.round(Number(merged.consistencyLock) || 0), 0, 100);
    merged.featherPx = clamp(Math.round(Number(merged.featherPx) || 0), 0, 50);
    merged.contextMultiplier = clamp(
      Math.round((Number(merged.contextMultiplier) || 1.4) * 10) / 10,
      1.0,
      2.5
    );
    merged.maxInferSize = clamp(
      Math.round((Number(merged.maxInferSize) || 1536) / 32) * 32,
      768,
      2560
    );
    merged.colorRestore = merged.colorRestore !== false;
    merged.fillMaskHoles = Boolean(merged.fillMaskHoles);
    merged.hdRestore = merged.hdRestore !== false;
    merged.preserveGrain = merged.preserveGrain !== false;
    if (!merged.presets.some((p) => p.id === merged.activePresetId)) {
      merged.activePresetId = merged.presets[0].id;
    }
    return merged;
  }

  function loadLocalUiState() {
    try {
      const raw = localStorage.getItem(STORAGE_KEY);
      if (!raw) return cloneDefaultUiState();
      return sanitizeUiState(JSON.parse(raw));
    } catch {
      return cloneDefaultUiState();
    }
  }

  // Shared synced UI config (synced bidirectionally with PS UXP Lite via /api/ui-sync)
  let ui = loadLocalUiState();

  // Workspace runtime state
  const ws = {
    sessionId: null,
    fileName: "",
    origWidth: 0,
    origHeight: 0,
    proxyWidth: 0,
    proxyHeight: 0,
    hasIcc: false,
    hasExif: false,
    undoCount: 0,

    originalProxyImg: null,
    currentProxyImg: null,

    // Viewport transform
    zoom: 1,
    panX: 0,
    panY: 0,
    minZoom: 0.15,
    maxZoom: 8.0,

    // Photoshop Selection Tools & State
    tool: "rect", // "rect" | "lasso" | "poly" | "brush" | "sam" | "eraser"
    selOp: "new", // "new" | "add" | "sub"
    brushSize: 48,
    quickMaskVisible: true, // Q key: rubylith red fill + marching ants vs pure ants
    maskHidden: false, // H key: hide selection overlay temporarily
    hasSelection: false,
    selBbox: null, // { minX, minY, maxX, maxY } in proxy pixels
    boundaryPixels: null, // Int32Array [x0, y0, x1, y1, ...] for crisp marching ants
    antsPhase: 0,
    antsRaf: null,
    antsLastTs: 0,

    // Mask Undo & Persisted Selection
    maskHistory: [], // Array<ImageData> up to 25 steps
    lastMaskDataUrl: null,
    undoMaskStack: [], // Parallel to server undo_count
    pendingMaskByTaskId: new Map(), // taskId -> maskDataUrl

    // Active pointer interaction
    isDragging: false,
    dragOp: "new",
    dragRect: null, // { x1, y1, x2, y2 }
    lassoPts: [], // Array<{ x, y }>
    polyPts: [], // Array<{ x, y }>
    polyCursor: null,
    brushPts: [],
    isSpaceDown: false,
    isPanning: false,
    panStartX: 0,
    panStartY: 0,
    panOriginX: 0,
    panOriginY: 0,
    isSamBusy: false,

    // Compare modes
    isHoldingCompare: false,
    splitEnabled: false,
    splitRatio: 0.5,
    isDraggingSplit: false,

    // Pointer tracking
    lastPointerClientX: 0,
    lastPointerClientY: 0,
    pointerInsideViewport: false,

    // Optional reference image (image_02)
    refImage: null, // { dataUrl, name, width, height }

    // Queue tracking
    lastQueueTasks: [],
    appliedCompletedIds: new Set(),
    hiddenTaskIds: new Set(),
    isSubmitting: false,

    // Sync bookkeeping
    isApplyingRemote: false,
    pushSyncTimer: null,
    isInteractingSlider: false,
  };

  const $ = (id) => document.getElementById(id);

  // Offscreen canonical binary selection mask canvas (alpha 0 or 255)
  const maskBinCanvas = document.createElement("canvas");
  const maskBinCtx = maskBinCanvas.getContext("2d", { willReadFrequently: true });

  const baseCtx = $("baseCanvas").getContext("2d");
  const maskOverlayCtx = $("maskOverlayCanvas").getContext("2d");
  const antsCtx = $("antsCanvas").getContext("2d");
  const previewCtx = $("previewCanvas").getContext("2d");

  let toastTimer = null;
  function showToast(msg, kind = "") {
    const t = $("toast");
    t.textContent = msg;
    t.className = "toast" + (kind ? " " + kind : "");
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => t.classList.add("hidden"), kind === "error" ? 4500 : 2500);
  }

  function clamp(v, min, max) {
    return Math.min(max, Math.max(min, v));
  }

  function escapeHtml(s) {
    return String(s || "")
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;");
  }

  function setSyncIndicator(status, text) {
    const dot = $("syncDot");
    const lbl = $("syncText");
    if (dot) dot.className = "sync-dot" + (status ? " " + status : "");
    if (lbl) lbl.textContent = text;
  }

  // ==================== Multi-Client Sync (/api/ui-sync <-> PS Lite) ====================

  function saveUiState(skipRemotePush = false) {
    if (!skipRemotePush && !ws.isApplyingRemote) {
      ui.updatedAt = Date.now();
    }
    try {
      localStorage.setItem(STORAGE_KEY, JSON.stringify(ui));
    } catch {}
    if (!skipRemotePush && !ws.isApplyingRemote) {
      setSyncIndicator("syncing", "同步中...");
      clearTimeout(ws.pushSyncTimer);
      ws.pushSyncTimer = setTimeout(async () => {
        try {
          const res = await fetch("/api/ui-sync", {
            method: "PUT",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify(ui),
          });
          const data = await res.json();
          if (res.ok && data && data.state) {
            ui.updatedAt = Math.max(ui.updatedAt || 0, Number(data.state.updatedAt) || 0);
            try {
              localStorage.setItem(STORAGE_KEY, JSON.stringify(ui));
            } catch {}
            setSyncIndicator("", "已与 PS 同步");
          } else {
            setSyncIndicator("offline", "同步异常");
          }
        } catch {
          setSyncIndicator("offline", "离线模式");
        }
      }, 200);
    }
  }

  function applyUiToDOM() {
    renderPresetGrid();
    const isStd = ui.activeTab === "standard";
    const isFree = ui.activeTab === "freeform";
    const isSeg = ui.activeTab === "seg";
    $("tab-standard").classList.toggle("active", isStd);
    $("tab-standard").setAttribute("aria-selected", String(isStd));
    $("tab-freeform").classList.toggle("active", isFree);
    $("tab-freeform").setAttribute("aria-selected", String(isFree));
    if ($("tab-seg")) {
      $("tab-seg").classList.toggle("active", isSeg);
      $("tab-seg").setAttribute("aria-selected", String(isSeg));
    }
    $("panel-standard").classList.toggle("hidden", !isStd);
    $("panel-freeform").classList.toggle("hidden", !isFree);
    if ($("panel-seg")) $("panel-seg").classList.toggle("hidden", !isSeg);
    if ($("qwen-shared-controls")) $("qwen-shared-controls").classList.toggle("hidden", isSeg);
    if ($("btn-generate")) $("btn-generate").classList.toggle("hidden", isSeg);

    $("slider-feather").value = String(ui.featherPx);
    $("val-feather").textContent = `${ui.featherPx}px`;
    $("chk-color-restore").checked = Boolean(ui.colorRestore);

    document.querySelectorAll("[data-mode]").forEach((b) => {
      b.classList.toggle("active", b.dataset.mode === ui.mode);
    });

    syncDynamicStrengthSlider();
    syncGenerateButton();
    renderSelectionPill();

    if (!$("view-settings").classList.contains("hidden")) {
      syncSettingsUI();
    }
  }

  async function pullUiSyncFromServer(pushIfServerEmpty = false) {
    if (ws.isInteractingSlider) return;
    try {
      const res = await fetch("/api/ui-sync", { cache: "no-store" });
      if (!res.ok) return;
      const data = await res.json();
      const remote = data && data.state;
      if (!remote) return;
      const remoteTs = Number(remote.updatedAt) || 0;
      const localTs = Number(ui.updatedAt) || 0;
      if (remoteTs > localTs) {
        ws.isApplyingRemote = true;
        try {
          ui = sanitizeUiState({ ...ui, ...remote });
          try {
            localStorage.setItem(STORAGE_KEY, JSON.stringify(ui));
          } catch {}
          applyUiToDOM();
          setSyncIndicator("", "已同步 PS 端最新设置");
        } finally {
          ws.isApplyingRemote = false;
        }
      } else if (pushIfServerEmpty && remoteTs === 0) {
        saveUiState(false);
      } else {
        setSyncIndicator("", "已与 PS 同步");
      }
    } catch {
      setSyncIndicator("offline", "后端离线");
    }
  }

  // ==================== Health Check ====================

  async function checkHealth(showFeedback = false) {
    const dot = $("status-dot");
    try {
      const res = await fetch("/api/health", { cache: "no-store" });
      const data = await res.json();
      const online = Boolean(data && data.sd_ready);
      dot.className = "status-dot " + (online ? "online" : "");
      const badge = $("info-conn-badge");
      badge.className = online ? "pill-online" : "pill-offline";
      badge.textContent = online ? "在线" : "ComfyUI 离线";

      const caps = (data.sd_status && data.sd_status.capabilities) || {};
      const unets = Array.isArray(caps.available_unets) ? caps.available_unets : [];
      const hasTurbo = unets.some((u) => String(u).toLowerCase().includes("turbo"));
      $("info-engine").textContent = hasTurbo
        ? "Qwen-Image-2.1 Turbo 9步"
        : "Qwen-Image-2.1 Base";

      const encBase = caps.has_goohai_encoder ? "GH 编码 (+40%)" : "Native 编码";
      $("info-encoder").textContent = caps.has_vosr2 ? `${encBase} · VOSR2高清` : encBase;

      const devices = data.sd_status && data.sd_status.devices;
      if (Array.isArray(devices) && devices.length > 0) {
        const d0 = devices[0];
        const freeGb = ((d0.vram_free || 0) / 1073741824).toFixed(1);
        const totGb = ((d0.vram_total || 0) / 1073741824).toFixed(1);
        $("info-vram").textContent = `${freeGb} / ${totGb} GB 可用`;
      } else {
        $("info-vram").textContent = online ? "已就绪" : "等待 ComfyUI";
      }

      if (showFeedback) {
        showToast(online ? "后端与 ComfyUI 连接正常，已同步多端配置" : "后端在线，ComfyUI 未就绪", online ? "success" : "error");
      }
    } catch {
      dot.className = "status-dot";
      $("info-conn-badge").className = "pill-offline";
      $("info-conn-badge").textContent = "离线";
      $("info-vram").textContent = "连接失败";
      if (showFeedback) showToast("无法连接本地后端服务", "error");
    }
  }

  // ==================== Preset Grid & PS Lite Panel Logic ====================

  function getActivePreset() {
    return ui.presets.find((p) => p.id === ui.activePresetId) || ui.presets[0];
  }

  function isCurrentModeErase() {
    if (ui.activeTab !== "standard") return false;
    const p = getActivePreset();
    return Boolean(p && p.taskType === "erase");
  }

  function renderPresetGrid() {
    const grid = $("preset-grid");
    grid.innerHTML = "";
    ui.presets.forEach((p) => {
      const btn = document.createElement("button");
      btn.type = "button";
      const active = p.id === ui.activePresetId;
      btn.className = "preset-tile" + (active ? " active" : "");
      btn.title = PRESET_TIPS[p.id] || `自定义预设模板：${p.template || p.name}`;
      const b = PRESET_BADGES[p.icon] || PRESET_BADGES.spark;
      const bg = active ? "#1473E6" : b.bg;
      const fg = active ? "#FFFFFF" : b.fg;
      btn.innerHTML =
        `<span class="preset-tile-icon" style="background:${bg};color:${fg};">${b.ch}</span>` +
        `<span class="preset-tile-label">${escapeHtml(p.name)}</span>`;
      btn.addEventListener("click", () => {
        ui.activePresetId = p.id;
        saveUiState();
        renderPresetGrid();
        syncDynamicStrengthSlider();
        syncGenerateButton();
      });
      grid.appendChild(btn);
    });
  }

  function syncDynamicStrengthSlider() {
    const slider = $("slider-lora-strength");
    const label = $("label-lora-strength");
    const valEl = $("val-lora-strength");
    if (isCurrentModeErase()) {
      label.textContent = "移除强度 (Remove LoRA)";
      slider.value = String(ui.eraseStrength);
      valEl.textContent = `${ui.eraseStrength}%`;
    } else {
      label.textContent = "一致性锁定 (0偏移约束)";
      slider.value = String(ui.consistencyLock);
      valEl.textContent = ui.consistencyLock === 0 ? "关闭" : `${ui.consistencyLock}%`;
    }
  }

  function switchTab(tab, skipSave = false) {
    ui.activeTab = (tab === "freeform" || tab === "seg") ? tab : "standard";
    if (!skipSave && ui.activeTab !== "seg") saveUiState();
    const isStd = ui.activeTab === "standard";
    const isFree = ui.activeTab === "freeform";
    const isSeg = ui.activeTab === "seg";
    $("tab-standard").classList.toggle("active", isStd);
    $("tab-standard").setAttribute("aria-selected", String(isStd));
    $("tab-freeform").classList.toggle("active", isFree);
    $("tab-freeform").setAttribute("aria-selected", String(isFree));
    if ($("tab-seg")) {
      $("tab-seg").classList.toggle("active", isSeg);
      $("tab-seg").setAttribute("aria-selected", String(isSeg));
    }
    $("panel-standard").classList.toggle("hidden", !isStd);
    $("panel-freeform").classList.toggle("hidden", !isFree);
    if ($("panel-seg")) $("panel-seg").classList.toggle("hidden", !isSeg);
    if ($("qwen-shared-controls")) $("qwen-shared-controls").classList.toggle("hidden", isSeg);
    if ($("btn-generate")) $("btn-generate").classList.toggle("hidden", isSeg);
    syncDynamicStrengthSlider();
    syncGenerateButton();
    if (isSeg && ws.sessionId && !webSeg.preparedSessionId) {
      ensureWebSegPrepared(false);
    }
  }

  function getOriginalSelectionSize() {
    if (!ws.hasSelection || !ws.selBbox || !ws.proxyWidth || !ws.proxyHeight) return null;
    const sx = ws.origWidth / ws.proxyWidth;
    const sy = ws.origHeight / ws.proxyHeight;
    const w = Math.max(1, Math.round((ws.selBbox.maxX - ws.selBbox.minX + 1) * sx));
    const h = Math.max(1, Math.round((ws.selBbox.maxY - ws.selBbox.minY + 1) * sy));
    return { w, h };
  }

  function renderSelectionPill() {
    const pill = $("btn-selection-pill");
    if (!ws.sessionId) {
      pill.className = "selection-pill mono";
      pill.textContent = "未打开图片";
      return;
    }
    const sel = getOriginalSelectionSize();
    if (sel) {
      const estCrop = Math.round(Math.max(sel.w, sel.h) * Math.max(1.0, ui.contextMultiplier));
      const modeTag =
        estCrop > ui.maxInferSize * 1.12
          ? ui.hdRestore
            ? " · VOSR2"
            : " · 缩放"
          : " · 1:1";
      pill.className = "selection-pill mono has-sel";
      pill.textContent = `选区 ${sel.w}×${sel.h}${modeTag}`;
    } else {
      const fullTag =
        Math.max(ws.origWidth, ws.origHeight) > ui.maxInferSize * 1.12 && ui.hdRestore
          ? " · VOSR2"
          : "";
      pill.className = "selection-pill mono";
      pill.textContent = `整图 ${ws.origWidth}×${ws.origHeight}${fullTag}`;
    }
  }

  function syncGenerateButton() {
    const btn = $("btn-generate");
    const txt = $("btn-generate-text");
    if (!ws.sessionId) {
      btn.classList.add("disabled");
      txt.textContent = "请先打开图片";
      return;
    }
    if (ws.isSubmitting) {
      btn.classList.add("disabled");
      txt.textContent = "提交任务中...";
      return;
    }
    const isErase = isCurrentModeErase();
    const promptTxt =
      ui.activeTab === "freeform"
        ? $("textarea-prompt").value.trim()
        : $("input-tweak").value.trim();

    if (isErase && !ws.hasSelection && !promptTxt) {
      btn.classList.add("disabled");
      txt.textContent = "请先框选/涂抹消除区域";
      return;
    }
    if (ui.activeTab === "freeform" && !ws.hasSelection && !promptTxt) {
      btn.classList.add("disabled");
      txt.textContent = "请输入整图编辑指令";
      return;
    }

    btn.classList.remove("disabled");
    txt.textContent = ws.hasSelection ? "运行 AI 局部生成" : "运行 AI 整图生成";
  }

  // ==================== Settings View & Template Editor (Synced with PS Lite!) ====================

  function syncSettingsUI() {
    document.querySelectorAll("[data-engine]").forEach((b) => {
      b.classList.toggle("active", b.dataset.engine === ui.eraseEngine);
    });
    $("slider-context").value = String(Math.round(ui.contextMultiplier * 10));
    $("val-context").textContent = `${ui.contextMultiplier.toFixed(1)}x`;
    $("slider-max-infer").value = String(ui.maxInferSize);
    $("val-max-infer").textContent = `${ui.maxInferSize}px`;
    document.querySelectorAll("[data-infer-preset]").forEach((c) => {
      c.classList.toggle("active", Number(c.dataset.inferPreset) === ui.maxInferSize);
    });
    $("toggle-fill-holes").setAttribute("aria-checked", String(Boolean(ui.fillMaskHoles)));
    $("chk-hd-restore").checked = Boolean(ui.hdRestore);
    $("chk-preserve-grain").checked = Boolean(ui.preserveGrain);
    populateTemplateSelect();
  }

  function populateTemplateSelect() {
    const sel = $("select-template");
    const prev = sel.value || ui.activePresetId;
    sel.innerHTML = "";
    ui.presets.forEach((p) => {
      const opt = document.createElement("option");
      opt.value = p.id;
      opt.textContent = p.name + (p.builtin ? "" : " (自定义)");
      sel.appendChild(opt);
    });
    const chosen = ui.presets.some((p) => p.id === prev) ? prev : ui.presets[0].id;
    sel.value = chosen;
    syncTemplateEditor();
  }

  function syncTemplateEditor() {
    const id = $("select-template").value;
    const p = ui.presets.find((x) => x.id === id);
    if (!p) return;
    $("textarea-template").value = p.template || "";
    $("btn-delete-custom-preset").classList.toggle("hidden", Boolean(p.builtin));
  }

  // ==================== Image Upload & Proxy Loading ====================

  function loadImage(url) {
    return new Promise((resolve, reject) => {
      const img = new Image();
      img.onload = () => resolve(img);
      img.onerror = () => reject(new Error("加载图像失败"));
      img.src = url;
    });
  }

  async function uploadFile(file) {
    if (!file) return;
    showToast(`正在上传并解析 ${file.name}...`);
    const form = new FormData();
    form.append("file", file);
    try {
      const res = await fetch("/api/upload", { method: "POST", body: form });
      const data = await res.json();
      if (!res.ok) throw new Error(data.error || "上传失败");

      ws.sessionId = data.session_id;
      ws.fileName = file.name;
      ws.origWidth = data.width;
      ws.origHeight = data.height;
      ws.proxyWidth = data.proxy_width;
      ws.proxyHeight = data.proxy_height;
      ws.hasIcc = Boolean(data.has_icc);
      ws.hasExif = Boolean(data.has_exif);
      ws.undoCount = data.undo_count || 0;
      ws.maskHistory = [];
      ws.undoMaskStack = [];
      ws.lastMaskDataUrl = null;
      ws.polyPts = [];
      ws.maskHidden = false;

      const img = await loadImage(`${data.proxy_url}?t=${Date.now()}`);
      ws.originalProxyImg = img;
      ws.currentProxyImg = img;

      const pw = img.naturalWidth;
      const ph = img.naturalHeight;
      ws.proxyWidth = pw;
      ws.proxyHeight = ph;

      ["baseCanvas", "maskOverlayCanvas", "antsCanvas", "previewCanvas"].forEach((id) => {
        const c = $(id);
        c.width = pw;
        c.height = ph;
      });
      maskBinCanvas.width = pw;
      maskBinCanvas.height = ph;
      maskBinCtx.clearRect(0, 0, pw, ph);
      $("stage").style.width = `${pw}px`;
      $("stage").style.height = `${ph}px`;

      $("dropzone").classList.add("hidden");
      $("stage").classList.remove("hidden");

      resetWebSegForSession();
      rebuildSelectionState();
      redrawBaseCanvas();
      fitImageToViewport();
      resetTelemetry();
      updateStatusBar();
      updateToolbarButtons();
      syncGenerateButton();
      if (ui.activeTab === "seg") {
        ensureWebSegPrepared(false);
      }
      showToast("原图已打开，可使用左侧 PS 选区工具或右侧「智能选区」", "success");
    } catch (err) {
      showToast(err.message || "上传失败", "error");
    }
  }

  async function refreshCurrentProxy() {
    if (!ws.sessionId) return;
    const img = await loadImage(`/api/proxy/${encodeURIComponent(ws.sessionId)}?t=${Date.now()}`);
    ws.currentProxyImg = img;
    redrawBaseCanvas();
  }

  // ==================== Canvas Rendering & Marching Ants ====================

  function redrawBaseCanvas() {
    const img = ws.currentProxyImg;
    if (!img) return;
    const w = $("baseCanvas").width;
    const h = $("baseCanvas").height;
    baseCtx.clearRect(0, 0, w, h);

    if (ws.isHoldingCompare && ws.originalProxyImg) {
      baseCtx.drawImage(ws.originalProxyImg, 0, 0, w, h);
      return;
    }

    if (ws.splitEnabled && ws.originalProxyImg) {
      const splitX = Math.round(w * ws.splitRatio);
      baseCtx.save();
      baseCtx.beginPath();
      baseCtx.rect(0, 0, splitX, h);
      baseCtx.clip();
      baseCtx.drawImage(ws.originalProxyImg, 0, 0, w, h);
      baseCtx.restore();

      baseCtx.save();
      baseCtx.beginPath();
      baseCtx.rect(splitX, 0, w - splitX, h);
      baseCtx.clip();
      baseCtx.drawImage(img, 0, 0, w, h);
      baseCtx.restore();

      $("splitHandle").style.left = `${ws.splitRatio * 100}%`;
      $("splitHandle").classList.remove("hidden");
    } else {
      $("splitHandle").classList.add("hidden");
      baseCtx.drawImage(img, 0, 0, w, h);
    }
  }

  function pushMaskHistorySnapshot() {
    if (!maskBinCanvas.width || !maskBinCanvas.height) return;
    const snap = maskBinCtx.getImageData(0, 0, maskBinCanvas.width, maskBinCanvas.height);
    ws.maskHistory.push(snap);
    if (ws.maskHistory.length > 25) ws.maskHistory.shift();
  }

  function rebuildSelectionState() {
    const w = maskBinCanvas.width;
    const h = maskBinCanvas.height;
    if (!w || !h) {
      ws.hasSelection = false;
      ws.selBbox = null;
      ws.boundaryPixels = null;
      stopAntsLoop();
      return;
    }
    const imgData = maskBinCtx.getImageData(0, 0, w, h);
    const d = imgData.data;

    let minX = w,
      minY = h,
      maxX = -1,
      maxY = -1;
    const boundary = [];

    // Binarize & extract 1px exact selection contour for Photoshop marching ants
    for (let y = 0; y < h; y++) {
      const row = y * w;
      for (let x = 0; x < w; x++) {
        const idx = (row + x) << 2;
        const inside = d[idx + 3] >= 128;
        if (!inside) {
          d[idx + 3] = 0;
          continue;
        }
        d[idx] = 255;
        d[idx + 1] = 255;
        d[idx + 2] = 255;
        d[idx + 3] = 255;

        if (x < minX) minX = x;
        if (x > maxX) maxX = x;
        if (y < minY) minY = y;
        if (y > maxY) maxY = y;

        const isEdge =
          x === 0 ||
          x === w - 1 ||
          y === 0 ||
          y === h - 1 ||
          d[idx - 4 + 3] < 128 ||
          d[idx + 4 + 3] < 128 ||
          d[((row - w + x) << 2) + 3] < 128 ||
          d[((row + w + x) << 2) + 3] < 128;
        if (isEdge) {
          boundary.push(x, y);
        }
      }
    }
    maskBinCtx.putImageData(imgData, 0, 0);

    ws.hasSelection = maxX >= minX && maxY >= minY;
    ws.selBbox = ws.hasSelection ? { minX, minY, maxX, maxY } : null;
    ws.boundaryPixels = ws.hasSelection ? new Int32Array(boundary) : null;

    redrawMaskOverlay();
    renderSelectionPill();
    updateToolbarButtons();
    syncGenerateButton();

    if (ws.hasSelection && !ws.maskHidden && !ws.isHoldingCompare) {
      startAntsLoop();
    } else {
      stopAntsLoop();
      antsCtx.clearRect(0, 0, w, h);
    }
  }

  function redrawMaskOverlay() {
    const w = maskBinCanvas.width;
    const h = maskBinCanvas.height;
    maskOverlayCtx.clearRect(0, 0, w, h);
    if (!ws.hasSelection || !ws.quickMaskVisible || ws.maskHidden || ws.isHoldingCompare) {
      return;
    }
    maskOverlayCtx.save();
    maskOverlayCtx.drawImage(maskBinCanvas, 0, 0);
    maskOverlayCtx.globalCompositeOperation = "source-in";
    maskOverlayCtx.fillStyle = "#ff2438";
    maskOverlayCtx.fillRect(0, 0, w, h);
    maskOverlayCtx.restore();
  }

  function drawMarchingAntsFrame() {
    const w = antsCtx.canvas.width;
    const h = antsCtx.canvas.height;
    antsCtx.clearRect(0, 0, w, h);
    const pts = ws.boundaryPixels;
    if (!pts || !pts.length || ws.maskHidden || ws.isHoldingCompare) return;

    const img = antsCtx.createImageData(w, h);
    const out = img.data;
    const phase = ws.antsPhase;
    // Scale dash period inversely with zoom so ants always look crisp on screen!
    const period = Math.max(4, Math.round(8 / Math.max(0.25, ws.zoom)));
    const half = period >> 1;

    for (let i = 0; i < pts.length; i += 2) {
      const x = pts[i];
      const y = pts[i + 1];
      const off = (y * w + x) << 2;
      const white = ((x + y + phase) % period) < half;
      const c = white ? 255 : 0;
      out[off] = c;
      out[off + 1] = c;
      out[off + 2] = c;
      out[off + 3] = 245;
    }
    antsCtx.putImageData(img, 0, 0);
  }

  function startAntsLoop() {
    if (ws.antsRaf) return;
    const tick = (ts) => {
      if (!ws.hasSelection || ws.maskHidden || ws.isHoldingCompare) {
        ws.antsRaf = null;
        return;
      }
      if (!document.hidden && ts - ws.antsLastTs >= 85) {
        ws.antsLastTs = ts;
        ws.antsPhase = (ws.antsPhase + 1) % 256;
        drawMarchingAntsFrame();
      }
      ws.antsRaf = requestAnimationFrame(tick);
    };
    ws.antsRaf = requestAnimationFrame(tick);
  }

  function stopAntsLoop() {
    if (ws.antsRaf) {
      cancelAnimationFrame(ws.antsRaf);
      ws.antsRaf = null;
    }
  }

  function exportBinaryMaskDataUrl() {
    const w = maskBinCanvas.width;
    const h = maskBinCanvas.height;
    const out = document.createElement("canvas");
    out.width = w;
    out.height = h;
    const ctx = out.getContext("2d");
    ctx.fillStyle = "#000000";
    ctx.fillRect(0, 0, w, h);
    ctx.drawImage(maskBinCanvas, 0, 0);
    return out.toDataURL("image/png");
  }

  async function restoreMaskFromDataUrl(dataUrl) {
    if (!dataUrl || !maskBinCanvas.width) return false;
    const img = await loadImage(dataUrl);
    const w = maskBinCanvas.width;
    const h = maskBinCanvas.height;
    pushMaskHistorySnapshot();
    const tmp = document.createElement("canvas");
    tmp.width = w;
    tmp.height = h;
    const tctx = tmp.getContext("2d");
    tctx.drawImage(img, 0, 0, w, h);
    const td = tctx.getImageData(0, 0, w, h);
    const d = td.data;
    for (let i = 0; i < d.length; i += 4) {
      const v = d[i] >= 128 ? 255 : 0;
      d[i] = 255;
      d[i + 1] = 255;
      d[i + 2] = 255;
      d[i + 3] = v;
    }
    maskBinCtx.putImageData(td, 0, 0);
    ws.maskHidden = false;
    rebuildSelectionState();
    return true;
  }

  function clearSelection(recordUndo = true) {
    if (!ws.hasSelection && ws.polyPts.length === 0) return;
    if (ws.polyPts.length > 0) {
      ws.polyPts = [];
      ws.polyCursor = null;
      redrawPreviewCanvas();
      return;
    }
    if (recordUndo) pushMaskHistorySnapshot();
    maskBinCtx.clearRect(0, 0, maskBinCanvas.width, maskBinCanvas.height);
    ws.maskHidden = false;
    rebuildSelectionState();
  }

  function invertSelection() {
    if (!ws.sessionId || !maskBinCanvas.width) return;
    pushMaskHistorySnapshot();
    const w = maskBinCanvas.width;
    const h = maskBinCanvas.height;
    const imgData = maskBinCtx.getImageData(0, 0, w, h);
    const d = imgData.data;
    for (let i = 0; i < d.length; i += 4) {
      const inv = d[i + 3] >= 128 ? 0 : 255;
      d[i] = 255;
      d[i + 1] = 255;
      d[i + 2] = 255;
      d[i + 3] = inv;
    }
    maskBinCtx.putImageData(imgData, 0, 0);
    ws.maskHidden = false;
    rebuildSelectionState();
    showToast("已反选选区 (Ctrl+Shift+I)");
  }

  function redrawPreviewCanvas() {
    const w = previewCtx.canvas.width;
    const h = previewCtx.canvas.height;
    previewCtx.clearRect(0, 0, w, h);
    const lw = Math.max(1, 1.5 / ws.zoom);

    // 1. Live Rectangle Marquee / SAM Box Preview
    if (ws.dragRect) {
      const rx = Math.min(ws.dragRect.x1, ws.dragRect.x2);
      const ry = Math.min(ws.dragRect.y1, ws.dragRect.y2);
      const rw = Math.abs(ws.dragRect.x2 - ws.dragRect.x1);
      const rh = Math.abs(ws.dragRect.y2 - ws.dragRect.y1);
      const isSamBox = ws.tool === "sambox";
      previewCtx.save();
      previewCtx.fillStyle = isSamBox
        ? "rgba(45, 157, 120, 0.20)"
        : (ws.dragOp === "sub" ? "rgba(251, 191, 36, 0.14)" : "rgba(20, 115, 230, 0.16)");
      previewCtx.fillRect(rx, ry, rw, rh);
      previewCtx.lineWidth = lw;
      previewCtx.strokeStyle = "#000";
      previewCtx.strokeRect(rx, ry, rw, rh);
      previewCtx.setLineDash([5 / ws.zoom, 4 / ws.zoom]);
      previewCtx.strokeStyle = isSamBox ? "#4ce0b3" : (ws.dragOp === "sub" ? "#fbbf24" : "#ffffff");
      previewCtx.strokeRect(rx, ry, rw, rh);
      previewCtx.restore();
    }

    // 2. Live Freehand Lasso Preview
    if (ws.lassoPts.length > 1) {
      previewCtx.save();
      previewCtx.beginPath();
      previewCtx.moveTo(ws.lassoPts[0].x, ws.lassoPts[0].y);
      for (let i = 1; i < ws.lassoPts.length; i++) {
        previewCtx.lineTo(ws.lassoPts[i].x, ws.lassoPts[i].y);
      }
      previewCtx.closePath();
      previewCtx.fillStyle =
        ws.dragOp === "sub" ? "rgba(251, 191, 36, 0.14)" : "rgba(20, 115, 230, 0.16)";
      previewCtx.fill();
      previewCtx.lineWidth = lw;
      previewCtx.strokeStyle = "#000";
      previewCtx.stroke();
      previewCtx.setLineDash([5 / ws.zoom, 4 / ws.zoom]);
      previewCtx.strokeStyle = ws.dragOp === "sub" ? "#fbbf24" : "#ffffff";
      previewCtx.stroke();
      previewCtx.restore();
    }

    // 3. Live Polygonal Lasso Preview
    if (ws.polyPts.length > 0) {
      previewCtx.save();
      previewCtx.beginPath();
      previewCtx.moveTo(ws.polyPts[0].x, ws.polyPts[0].y);
      for (let i = 1; i < ws.polyPts.length; i++) {
        previewCtx.lineTo(ws.polyPts[i].x, ws.polyPts[i].y);
      }
      if (ws.polyCursor) {
        previewCtx.lineTo(ws.polyCursor.x, ws.polyCursor.y);
      }
      previewCtx.lineWidth = lw;
      previewCtx.strokeStyle = "#000";
      previewCtx.stroke();
      previewCtx.setLineDash([5 / ws.zoom, 4 / ws.zoom]);
      previewCtx.strokeStyle = "#ffffff";
      previewCtx.stroke();

      // Magnetic close circle on vertex 0
      const p0 = ws.polyPts[0];
      const snapDist = 11 / ws.zoom;
      const nearStart =
        ws.polyPts.length >= 3 &&
        ws.polyCursor &&
        Math.hypot(ws.polyCursor.x - p0.x, ws.polyCursor.y - p0.y) <= snapDist;
      previewCtx.setLineDash([]);
      previewCtx.beginPath();
      previewCtx.arc(p0.x, p0.y, (nearStart ? 6 : 3.5) / ws.zoom, 0, Math.PI * 2);
      previewCtx.fillStyle = nearStart ? "#1473e6" : "#ffffff";
      previewCtx.fill();
      previewCtx.strokeStyle = "#000";
      previewCtx.stroke();
      previewCtx.restore();
    }

    // 4. Live Brush / Eraser Stroke Preview
    if (ws.brushPts.length > 0) {
      previewCtx.save();
      previewCtx.lineCap = "round";
      previewCtx.lineJoin = "round";
      previewCtx.strokeStyle =
        ws.dragOp === "sub" ? "rgba(251, 191, 36, 0.55)" : "rgba(255, 36, 56, 0.48)";
      previewCtx.fillStyle = previewCtx.strokeStyle;
      if (ws.brushPts.length === 1) {
        previewCtx.beginPath();
        previewCtx.arc(ws.brushPts[0].x, ws.brushPts[0].y, ws.brushSize / 2, 0, Math.PI * 2);
        previewCtx.fill();
      } else {
        previewCtx.lineWidth = ws.brushSize;
        previewCtx.beginPath();
        previewCtx.moveTo(ws.brushPts[0].x, ws.brushPts[0].y);
        for (let i = 1; i < ws.brushPts.length; i++) {
          previewCtx.lineTo(ws.brushPts[i].x, ws.brushPts[i].y);
        }
        previewCtx.stroke();
      }
      previewCtx.restore();
    }
  }

  function commitShapeToMask(op, drawFn) {
    pushMaskHistorySnapshot();
    maskBinCtx.save();
    if (op === "new") {
      maskBinCtx.clearRect(0, 0, maskBinCanvas.width, maskBinCanvas.height);
      maskBinCtx.globalCompositeOperation = "source-over";
      maskBinCtx.fillStyle = "#ffffff";
      maskBinCtx.strokeStyle = "#ffffff";
    } else if (op === "sub") {
      maskBinCtx.globalCompositeOperation = "destination-out";
      maskBinCtx.fillStyle = "#000000";
      maskBinCtx.strokeStyle = "#000000";
    } else {
      maskBinCtx.globalCompositeOperation = "source-over";
      maskBinCtx.fillStyle = "#ffffff";
      maskBinCtx.strokeStyle = "#ffffff";
    }
    drawFn(maskBinCtx);
    maskBinCtx.restore();
    ws.maskHidden = false;
    rebuildSelectionState();
  }

  function commitPolygonSelection() {
    if (ws.polyPts.length < 3) {
      ws.polyPts = [];
      ws.polyCursor = null;
      redrawPreviewCanvas();
      return;
    }
    const pts = ws.polyPts.slice();
    const op = ws.dragOp;
    ws.polyPts = [];
    ws.polyCursor = null;
    redrawPreviewCanvas();
    commitShapeToMask(op, (ctx) => {
      ctx.beginPath();
      ctx.moveTo(pts[0].x, pts[0].y);
      for (let i = 1; i < pts.length; i++) ctx.lineTo(pts[i].x, pts[i].y);
      ctx.closePath();
      ctx.fill();
    });
  }

  // ==================== Web SAM 3.1 智能选区 (Aligned 1:1 with PS UXP Lite) ====================

  const WEB_SEG_GROUPS = [
    {
      title: "大面积布景与织物（展平 / 换色 / 提亮）",
      tags: ["背景墙", "布幔/帘", "桌布", "地面", "地毯", "家具", "窗/门", "服装", "人物"],
    },
    {
      title: "大类装饰与棚拍穿帮（消除 / 替换 / 整理）",
      tags: ["装饰道具", "绿植花艺", "灯具光源", "文字LOGO", "电线插座", "棚拍穿帮", "路人", "阴影反光"],
    },
  ];
  const WEB_SEG_FLATTEN = new Set(["桌布", "台布", "布料", "背景", "背景墙", "背景纸", "墙", "墙面", "布幔/帘", "布幔", "窗帘", "帘子", "床单", "地面", "地板", "地毯"]);
  const WEB_SEG_CLOTH = new Set(["衣服", "服装", "上衣", "外套", "礼服", "连衣裙", "裙子", "裙摆", "裤子", "围裙"]);

  const webSeg = {
    docId: null,
    preparedSessionId: null,
    epoch: 0,
    include: [],
    exclude: [],
    pointSeq: 1,
    activePointChannel: "点选1",
    posPoints: [],
    negPoints: [],
    boxSeq: 0,
    invert: false,
    fillHoles: true,
    useVitmatte: false,
    expandPx: 0,
    featherPx: 0,
    busy: false,
    composeTimer: null,
  };

  function setWebSegStatus(kind, text) {
    const dot = $("web-seg-dot");
    const lbl = $("web-seg-status");
    if (dot) {
      dot.classList.remove("ready", "busy", "error");
      if (kind) dot.classList.add(kind);
    }
    if (lbl) lbl.textContent = text;
  }

  function resetWebSegForSession() {
    webSeg.docId = null;
    webSeg.preparedSessionId = null;
    webSeg.epoch += 1;
    webSeg.include = [];
    webSeg.exclude = [];
    webSeg.pointSeq = 1;
    webSeg.activePointChannel = "点选1";
    webSeg.posPoints = [];
    webSeg.negPoints = [];
    webSeg.boxSeq = 0;
    webSeg.invert = false;
    renderWebSegUi();
    setWebSegStatus("", ws.sessionId ? "点击词条、点选或拉框自动同步画布" : "请先打开图片");
  }

  function renderWebSegUi() {
    const chipsEl = $("web-seg-chips");
    if (chipsEl) {
      chipsEl.innerHTML = "";
      if (!webSeg.include.length && !webSeg.exclude.length) {
        chipsEl.innerHTML = '<span class="slider-hint">未选对象 · 可点选/拉框或点击下方词条</span>';
      } else {
        webSeg.include.forEach((t) => {
          const el = document.createElement("span");
          el.className = "seg-chip inc";
          const suffix = (t === webSeg.activePointChannel && webSeg.posPoints.length)
            ? `(${webSeg.posPoints.length}点)` : "";
          el.textContent = `+${t}${suffix} ×`;
          el.addEventListener("click", () => {
            webSeg.include = webSeg.include.filter((x) => x !== t);
            if (t === webSeg.activePointChannel) {
              webSeg.posPoints = [];
              webSeg.negPoints = [];
            }
            renderWebSegUi();
            if (webSeg.include.length) composeWebSegToCanvas();
            else clearSelection(false);
          });
          chipsEl.appendChild(el);
        });
        webSeg.exclude.forEach((t) => {
          const el = document.createElement("span");
          el.className = "seg-chip exc";
          el.textContent = `-${t} ×`;
          el.addEventListener("click", () => {
            webSeg.exclude = webSeg.exclude.filter((x) => x !== t);
            renderWebSegUi();
            if (webSeg.include.length) composeWebSegToCanvas();
          });
          chipsEl.appendChild(el);
        });
      }
    }

    const groupsEl = $("web-seg-groups");
    if (groupsEl) {
      groupsEl.innerHTML = "";
      WEB_SEG_GROUPS.forEach((grp) => {
        const box = document.createElement("div");
        const title = document.createElement("div");
        title.className = "seg-group-title";
        title.textContent = grp.title;
        box.appendChild(title);
        const row = document.createElement("div");
        row.className = "seg-group-tags";
        grp.tags.forEach((tag) => {
          const btn = document.createElement("button");
          btn.type = "button";
          btn.className = "seg-tag-btn";
          if (webSeg.include.includes(tag)) btn.classList.add("inc");
          else if (webSeg.exclude.includes(tag)) btn.classList.add("exc");
          btn.textContent = tag;
          btn.addEventListener("click", (ev) => webSegToggleTerm(tag, Boolean(ev.altKey || ev.shiftKey)));
          btn.addEventListener("contextmenu", (ev) => {
            ev.preventDefault();
            webSegToggleTerm(tag, true);
          });
          row.appendChild(btn);
        });
        box.appendChild(row);
        groupsEl.appendChild(box);
      });
    }

    const inv = $("web-seg-invert");
    if (inv) inv.classList.toggle("danger-outline", webSeg.invert);
    const ptBtn = $("web-seg-tool-point");
    const bxBtn = $("web-seg-tool-box");
    if (ptBtn) ptBtn.classList.toggle("active", ws.tool === "sam");
    if (bxBtn) bxBtn.classList.toggle("active", ws.tool === "sambox");
  }

  async function ensureWebSegPrepared(force) {
    if (!ws.sessionId) {
      showToast("请先打开一张图片", "error");
      return false;
    }
    if (!force && webSeg.docId && webSeg.preparedSessionId === `${ws.sessionId}_${webSeg.epoch}`) {
      return true;
    }
    setWebSegStatus("busy", "正在同步画布到 SAM 3.1...");
    const src = $("baseCanvas");
    const maxSide = 2048;
    const scale = Math.min(maxSide / Math.max(src.width, src.height), 1);
    const w = Math.max(1, Math.round(src.width * scale));
    const h = Math.max(1, Math.round(src.height * scale));
    const tmp = document.createElement("canvas");
    tmp.width = w;
    tmp.height = h;
    tmp.getContext("2d").drawImage(src, 0, 0, w, h);
    const blob = await new Promise((resolve) => tmp.toBlob(resolve, "image/jpeg", 0.94));
    const docId = `web_${ws.sessionId}`;
    const resp = await fetch("/api/seg/prepare", {
      method: "POST",
      headers: {
        "Content-Type": "application/octet-stream",
        "X-Doc-Id": docId,
        "X-Pixel-Epoch": String(webSeg.epoch),
        "X-Pixel-Format": "jpeg",
        "X-Orig-Width": String(ws.origWidth || src.width),
        "X-Orig-Height": String(ws.origHeight || src.height),
        "X-Force-Refresh": force ? "1" : "0",
      },
      body: blob,
    });
    const data = await resp.json();
    if (!resp.ok) throw new Error(data.error || "画布同步失败");
    webSeg.docId = data.doc_id || docId;
    webSeg.preparedSessionId = `${ws.sessionId}_${webSeg.epoch}`;
    setWebSegStatus("ready", `画布就绪 ${w}×${h} (${data.elapsed_ms || 0}ms)`);
    return true;
  }

  async function composeWebSegToCanvas() {
    if (!webSeg.docId || !webSeg.include.length) return;
    const tw = maskBinCanvas.width;
    const th = maskBinCanvas.height;
    const resp = await fetch("/api/seg/compose", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        doc_id: webSeg.docId,
        include: webSeg.include,
        exclude: webSeg.exclude,
        expand_px: webSeg.expandPx,
        feather_px: webSeg.featherPx,
        fill_holes: webSeg.fillHoles,
        invert: webSeg.invert,
        output_mode: "target",
        target_width: tw,
        target_height: th,
        compact: false,
      }),
    });
    if (!resp.ok) {
      const t = await resp.text();
      throw new Error(t || "蒙版合成失败");
    }
    const buf = await resp.arrayBuffer();
    const dv = new DataView(buf);
    const mw = dv.getUint32(0, true);
    const mh = dv.getUint32(4, true);
    const ms = dv.getUint32(8, true);
    const gray = new Uint8Array(buf.slice(12));
    const tmp = document.createElement("canvas");
    tmp.width = mw;
    tmp.height = mh;
    const tctx = tmp.getContext("2d");
    const imgData = tctx.createImageData(mw, mh);
    const d = imgData.data;
    for (let i = 0, p = 0; i < gray.length; i++, p += 4) {
      d[p] = 255;
      d[p + 1] = 255;
      d[p + 2] = 255;
      d[p + 3] = gray[i] >= 128 ? 255 : 0;
    }
    tctx.putImageData(imgData, 0, 0);
    commitShapeToMask("new", (ctx) => {
      ctx.drawImage(tmp, 0, 0, tw, th);
    });
    setWebSegStatus("ready", `选区已更新 · ${webSeg.include.join("+")} (${ms}ms)`);
  }

  function scheduleWebSegCompose() {
    if (webSeg.composeTimer) clearTimeout(webSeg.composeTimer);
    webSeg.composeTimer = setTimeout(() => {
      composeWebSegToCanvas().catch((e) => setWebSegStatus("error", e.message));
    }, 35);
  }

  async function webSegQueryTerms(force) {
    const terms = Array.from(new Set([...webSeg.include, ...webSeg.exclude]))
      .filter((t) => !t.startsWith("点选") && !t.startsWith("框选"));
    if (!terms.length) {
      await composeWebSegToCanvas();
      return;
    }
    webSeg.busy = true;
    setWebSegStatus("busy", `SAM 3.1 识别中: ${terms.join(" + ")}...`);
    try {
      const ok = await ensureWebSegPrepared(false);
      if (!ok) return;
      const resp = await fetch("/api/seg/query", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({
          doc_id: webSeg.docId,
          terms,
          use_vitmatte: webSeg.useVitmatte,
          force: Boolean(force),
        }),
      });
      const data = await resp.json();
      if (!resp.ok) throw new Error(data.error || "SAM 3.1 识别失败");
      await composeWebSegToCanvas();
    } catch (err) {
      setWebSegStatus("error", err.message || "识别失败");
      showToast(err.message || "SAM 3.1 识别失败", "error");
    } finally {
      webSeg.busy = false;
    }
  }

  async function webSegToggleTerm(term, asExclude) {
    const clean = String(term || "").trim();
    if (!clean || webSeg.busy) return;
    if (asExclude) {
      webSeg.include = webSeg.include.filter((x) => x !== clean);
      if (webSeg.exclude.includes(clean)) {
        webSeg.exclude = webSeg.exclude.filter((x) => x !== clean);
        renderWebSegUi();
        if (webSeg.include.length) await composeWebSegToCanvas();
        return;
      }
      webSeg.exclude.push(clean);
    } else {
      webSeg.exclude = webSeg.exclude.filter((x) => x !== clean);
      if (webSeg.include.includes(clean)) {
        webSeg.include = webSeg.include.filter((x) => x !== clean);
        renderWebSegUi();
        if (webSeg.include.length) await composeWebSegToCanvas();
        else clearSelection(false);
        return;
      }
      webSeg.include.push(clean);
    }
    renderWebSegUi();
    await webSegQueryTerms(false);
  }

  async function runSamPointClick(imgX, imgY, op) {
    if (!ws.sessionId || ws.isSamBusy || webSeg.busy) return;
    const nx = clamp(imgX / Math.max(1, maskBinCanvas.width), 0, 1);
    const ny = clamp(imgY / Math.max(1, maskBinCanvas.height), 0, 1);
    const isNeg = op === "sub";
    if (isNeg && !webSeg.posPoints.length) {
      showToast("请先左键点击目标物体，再用 Alt/右键排除多余区域", "error");
      return;
    }
    ws.isSamBusy = true;
    webSeg.busy = true;
    setWebSegStatus("busy", `SAM 3.1 ${isNeg ? "减选" : "点选"}中 (${webSeg.activePointChannel})...`);
    try {
      const ok = await ensureWebSegPrepared(false);
      if (!ok) return;
      if (isNeg) webSeg.negPoints.push({ x: nx, y: ny });
      else webSeg.posPoints.push({ x: nx, y: ny });

      const ch = webSeg.activePointChannel;
      const resp = await fetch("/api/seg/points", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({
          doc_id: webSeg.docId,
          channel: ch,
          positive: webSeg.posPoints,
          negative: webSeg.negPoints,
          use_vitmatte: webSeg.useVitmatte,
        }),
      });
      const data = await resp.json();
      if (!resp.ok) throw new Error(data.error || "SAM3 点选失败");
      if (!webSeg.include.includes(ch)) webSeg.include.push(ch);
      renderWebSegUi();
      await composeWebSegToCanvas();
      const cov = Number((data.item && data.item.coverage_pct) || 0).toFixed(1);
      const ms = (data.item && data.item.elapsed_ms) || 0;
      setWebSegStatus("ready", `${ch} 就绪 (${cov}% · ${ms}ms)`);
      showToast(`SAM 3.1 已更新「${ch}」(${cov}%)`, "success");
    } catch (err) {
      setWebSegStatus("error", err.message || "SAM3 点选失败");
      showToast(err.message || "SAM3 点选失败", "error");
    } finally {
      ws.isSamBusy = false;
      webSeg.busy = false;
    }
  }

  async function runSamBoxDrag(rx, ry, rw, rh) {
    if (!ws.sessionId || ws.isSamBusy || webSeg.busy) return;
    const x = clamp(rx / Math.max(1, maskBinCanvas.width), 0, 1);
    const y = clamp(ry / Math.max(1, maskBinCanvas.height), 0, 1);
    const width = clamp(rw / Math.max(1, maskBinCanvas.width), 0.005, 1 - x);
    const height = clamp(rh / Math.max(1, maskBinCanvas.height), 0.005, 1 - y);
    ws.isSamBusy = true;
    webSeg.busy = true;
    webSeg.boxSeq += 1;
    const ch = `框选${webSeg.boxSeq}`;
    setWebSegStatus("busy", `SAM 3.1 框选贴合中 (${ch})...`);
    try {
      const ok = await ensureWebSegPrepared(false);
      if (!ok) return;
      const resp = await fetch("/api/seg/bbox", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({
          doc_id: webSeg.docId,
          channel: ch,
          x,
          y,
          width,
          height,
          use_vitmatte: webSeg.useVitmatte,
        }),
      });
      const data = await resp.json();
      if (!resp.ok) throw new Error(data.error || "SAM3 框选失败");
      if (!webSeg.include.includes(ch)) webSeg.include.push(ch);
      renderWebSegUi();
      await composeWebSegToCanvas();
      const cov = Number((data.item && data.item.coverage_pct) || 0).toFixed(1);
      const ms = (data.item && data.item.elapsed_ms) || 0;
      setWebSegStatus("ready", `${ch} 已贴合 (${cov}% · ${ms}ms)`);
      showToast(`SAM 3.1 已框选贴合「${ch}」(${cov}%)`, "success");
    } catch (err) {
      setWebSegStatus("error", err.message || "SAM3 框选失败");
      showToast(err.message || "SAM3 框选失败", "error");
    } finally {
      ws.isSamBusy = false;
      webSeg.busy = false;
    }
  }

  function webSegHandoff(mode) {
    if (!ws.hasSelection) {
      showToast("请先点选、拉框或点击语义词生成选区", "error");
      return;
    }
    if (mode === "erase") {
      ui.activePresetId = "erase";
      switchTab("standard");
      renderPresetGrid();
      syncDynamicStrengthSlider();
      syncGenerateButton();
      showToast("已切入「智能消除」，按 Alt+G 立即消除选区目标", "success");
    } else {
      const hasFlat = webSeg.include.some((t) => WEB_SEG_FLATTEN.has(t));
      const hasCloth = webSeg.include.some((t) => WEB_SEG_CLOTH.has(t));
      if (hasFlat) {
        ui.activePresetId = "wrinkle";
        switchTab("standard");
      } else if (hasCloth) {
        ui.activePresetId = "cloth";
        switchTab("standard");
      } else {
        switchTab("freeform");
      }
      renderPresetGrid();
      syncDynamicStrengthSlider();
      syncGenerateButton();
      showToast("已载入语义选区，可直接生成或继续画笔微调", "success");
    }
  }

  // ==================== Viewport Pan / Zoom / Cursor ====================

  function applyTransform() {
    $("stage").style.transform = `translate(${ws.panX}px, ${ws.panY}px) scale(${ws.zoom})`;
    $("zoomLabel").textContent = `${Math.round(ws.zoom * 100)}%`;
    updateBrushCursorVisual();
    if (ws.hasSelection && !ws.maskHidden) drawMarchingAntsFrame();
  }

  function fitImageToViewport() {
    if (!ws.currentProxyImg) return;
    const rect = $("viewport").getBoundingClientRect();
    const pad = 28;
    const availW = Math.max(100, rect.width - pad * 2);
    const availH = Math.max(100, rect.height - pad * 2);
    const scale = Math.min(
      availW / $("baseCanvas").width,
      availH / $("baseCanvas").height,
      1.0
    );
    ws.zoom = clamp(scale, ws.minZoom, ws.maxZoom);
    ws.panX = (rect.width - $("baseCanvas").width * ws.zoom) / 2;
    ws.panY = (rect.height - $("baseCanvas").height * ws.zoom) / 2;
    applyTransform();
  }

  function zoomToCenter(targetZoom) {
    if (!ws.currentProxyImg) return;
    const rect = $("viewport").getBoundingClientRect();
    zoomAtClientPoint(targetZoom, rect.left + rect.width / 2, rect.top + rect.height / 2);
  }

  function zoomAtClientPoint(newZoom, clientX, clientY) {
    const clamped = clamp(newZoom, ws.minZoom, ws.maxZoom);
    const rect = $("viewport").getBoundingClientRect();
    const vx = clientX - rect.left;
    const vy = clientY - rect.top;
    const imgX = (vx - ws.panX) / ws.zoom;
    const imgY = (vy - ws.panY) / ws.zoom;
    ws.zoom = clamped;
    ws.panX = vx - imgX * ws.zoom;
    ws.panY = vy - imgY * ws.zoom;
    applyTransform();
  }

  function clientToImageCoords(clientX, clientY) {
    const rect = $("viewport").getBoundingClientRect();
    return {
      x: (clientX - rect.left - ws.panX) / ws.zoom,
      y: (clientY - rect.top - ws.panY) / ws.zoom,
    };
  }

  function updateBrushCursorVisual() {
    const canOperate =
      Boolean(ws.sessionId) &&
      ws.pointerInsideViewport &&
      !ws.isSpaceDown &&
      !ws.isPanning &&
      !ws.isDraggingSplit &&
      !ws.isHoldingCompare &&
      !ws.isSamBusy;

    const showCircle = canOperate && (ws.tool === "brush" || ws.tool === "eraser");
    const showCross = canOperate && (ws.tool === "rect" || ws.tool === "sambox" || ws.tool === "lasso" || ws.tool === "poly");
    const showSam = canOperate && ws.tool === "sam";

    const vp = $("viewport");
    vp.classList.toggle("painting", showCircle);
    vp.classList.toggle("crosshair-mode", showCross);
    vp.classList.toggle("sam-mode", showSam);
    $("brushCursor").classList.toggle("hidden", !showCircle);
    if (!showCircle) return;

    const rect = vp.getBoundingClientRect();
    const d = Math.max(4, ws.brushSize * ws.zoom);
    const cur = $("brushCursor");
    cur.style.width = `${d}px`;
    cur.style.height = `${d}px`;
    cur.style.left = `${ws.lastPointerClientX - rect.left}px`;
    cur.style.top = `${ws.lastPointerClientY - rect.top}px`;
    cur.style.borderColor =
      ws.tool === "eraser" ? "rgba(251, 191, 36, 0.95)" : "rgba(255, 255, 255, 0.95)";
  }

  function setTool(tool) {
    if (ws.polyPts.length > 0 && tool !== "poly") {
      ws.polyPts = [];
      ws.polyCursor = null;
      redrawPreviewCanvas();
    }
    ws.tool = tool;
    document.querySelectorAll("#psToolbar .ps-tool").forEach((b) => {
      b.classList.toggle("active", b.dataset.tool === tool);
    });
    const isBrush = tool === "brush" || tool === "eraser";
    $("optBrushWrap").classList.toggle("hidden", !isBrush);
    const hintEl = $("optToolHint");
    hintEl.classList.toggle("hidden", isBrush);
    const hints = {
      rect: "拖拽拉框 · Shift 加选 · Alt 减选 · Ctrl+D 取消选区",
      lasso: "按住自由勾勒闭合选区 · Shift 加选 · Alt 减选",
      poly: "点击拉直线 · 双击/点起点/Enter 闭合 · Backspace 退点 · Esc 取消",
      sam: "左键点击物体智能抠选 · Alt/右键语义减选 · 换物体请点右侧「+ 新物体」",
      sambox: "拖拽绿框包住整个花纹/拼接物体，自动贴合边缘并补洞",
    };
    if (hints[tool]) hintEl.textContent = hints[tool];
    updateBrushCursorVisual();
    renderWebSegUi();
  }

  function setSelOp(op) {
    ws.selOp = op;
    document.querySelectorAll("#selOpGroup .sel-op-btn").forEach((b) => {
      b.classList.toggle("active", b.dataset.op === op);
    });
  }

  function setBrushSize(sz) {
    ws.brushSize = clamp(Math.round(sz), 6, 240);
    $("brushSizeSlider").value = String(ws.brushSize);
    $("brushSizeVal").textContent = String(ws.brushSize);
    updateBrushCursorVisual();
  }

  function updateToolbarButtons() {
    const hasSession = Boolean(ws.sessionId);
    $("btnInvertMask").disabled = !hasSession;
    $("btnClearMask").disabled = !hasSession || (!ws.hasSelection && ws.polyPts.length === 0);
    $("btnToggleMaskVis").disabled = !hasSession || !ws.hasSelection;
    $("btnRestoreMask").disabled = !hasSession || !ws.lastMaskDataUrl;
    $("btnUndo").disabled = !hasSession || (ws.maskHistory.length === 0 && ws.undoCount <= 0);
    $("btnExportJpg").disabled = !hasSession;
    $("btnExportPng").disabled = !hasSession;
  }

  function updateStatusBar() {
    if (!ws.sessionId) {
      $("statOrigSize").textContent = "原图：—";
    } else {
      const meta = [];
      if (ws.hasIcc) meta.push("ICC");
      if (ws.hasExif) meta.push("EXIF");
      const m = meta.length ? ` [${meta.join("+")}]` : "";
      $("statOrigSize").textContent = `原图：${ws.origWidth}×${ws.origHeight}${m}`;
    }
    $("statUndoCount").textContent = `Undo：${ws.undoCount}`;
  }

  function resetTelemetry() {
    $("statCropInfo").textContent = "上次生成：—";
    $("statScaleBadge").className = "mode-badge hidden";
    $("statScaleBadge").textContent = "";
    $("statElapsed").textContent = "耗时：—";
  }

  function applyTelemetry(t) {
    if (!t) return;
    ws.undoCount = t.undo_count ?? ws.undoCount;
    $("statCropInfo").textContent =
      t.task_type === "fullframe_edit"
        ? `整图：${t.crop_w}×${t.crop_h}`
        : `局部：${t.crop_w}×${t.crop_h}`;

    const badge = $("statScaleBadge");
    if (t.scale_mode === "hd_vosr2") {
      badge.className = "mode-badge native";
      badge.textContent = "VOSR2高清";
    } else if (t.scale_mode === "upscaled_crop") {
      badge.className = "mode-badge upscaled";
      badge.textContent = "局部放大";
    } else if (t.scale_mode === "upscaled_full") {
      badge.className = "mode-badge upscaled";
      badge.textContent = "整图放大";
    } else if (t.is_native_1to1) {
      badge.className = "mode-badge native";
      badge.textContent = "1:1无损";
    } else {
      badge.className = "mode-badge scaled";
      badge.textContent = "缩放补噪";
    }
    $("statElapsed").textContent = `耗时：${((t.elapsed_ms || 0) / 1000).toFixed(1)}s`;
    updateStatusBar();
    updateToolbarButtons();
  }

  // ==================== Generate & Shared Queue (/api/queue/enqueue) ====================

  function buildEffectiveTask() {
    if (ui.activeTab === "standard") {
      const p = getActivePreset();
      const tweak = $("input-tweak").value.trim();
      let prompt = "";
      if (p.taskType === "erase") {
        prompt = tweak ? `移除图像中的绿色区域，${tweak}` : "移除图像中的绿色区域";
      } else {
        const tpl = p.template || "{tweak}";
        if (tpl.includes("{tweak}")) {
          prompt = tpl.replace(/\{tweak\}/g, tweak ? `，${tweak}` : "").trim();
        } else {
          prompt = (tpl + (tweak ? `，${tweak}` : "")).trim();
        }
      }
      return {
        taskType: p.taskType || "local_edit",
        taskLabel: p.name,
        prompt,
      };
    }
    const raw = $("textarea-prompt").value.trim();
    const shortLabel = raw ? (raw.length > 10 ? raw.slice(0, 10) + "…" : raw) : "自由编辑";
    return {
      taskType: "local_edit",
      taskLabel: shortLabel,
      prompt: raw,
    };
  }

  async function handleGenerate() {
    if (!ws.sessionId || ws.isSubmitting) return;
    if (ws.polyPts.length >= 3) {
      commitPolygonSelection();
    }

    const { taskType, taskLabel, prompt } = buildEffectiveTask();
    const hasSel = ws.hasSelection;
    if (taskType === "erase" && !hasSel && !prompt) {
      showToast("智能消除请先用左侧选区工具框选或涂抹区域", "error");
      return;
    }
    if (!hasSel && !prompt) {
      showToast("无选区整图编辑请先输入编辑指令", "error");
      return;
    }

    let maskDataUrl = null;
    if (hasSel) {
      maskDataUrl = exportBinaryMaskDataUrl();
      ws.lastMaskDataUrl = maskDataUrl;
    }

    const effectiveTaskType = hasSel ? taskType : "fullframe_edit";
    const isErase = effectiveTaskType === "erase";

    const spec = {
      session_id: ws.sessionId,
      photo_name: ws.fileName || "Web_Image",
      task_label: taskLabel,
      task_type: effectiveTaskType,
      mask_base64: maskDataUrl || undefined,
      ref_image_base64:
        ui.activeTab === "freeform" && ws.refImage ? ws.refImage.dataUrl : undefined,
      prompt: prompt || undefined,
      mode: ui.mode,
      erase_engine: ui.eraseEngine,
      mask_render_mode: isErase
        ? ui.eraseEngine === "pruna"
          ? "red_outline"
          : "green_fill"
        : "none",
      erase_weight: isErase ? Number((ui.eraseStrength / 100).toFixed(2)) : undefined,
      enable_consistency_lora: !isErase && ui.consistencyLock > 0,
      consistency_weight: !isErase ? Number((ui.consistencyLock / 100).toFixed(2)) : 0,
      color_restore_strength: ui.colorRestore ? 1.0 : 0.0,
      context_multiplier: ui.contextMultiplier,
      max_infer_size: ui.maxInferSize,
      feather_px: ui.featherPx,
      feather_mode: "px",
      fill_mask_holes: ui.fillMaskHoles,
      preserve_grain: ui.preserveGrain,
      enable_hd_restore: ui.hdRestore !== false,
    };

    ws.isSubmitting = true;
    syncGenerateButton();
    try {
      const res = await fetch("/api/queue/enqueue", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(spec),
      });
      const data = await res.json();
      if (!res.ok) throw new Error(data.error || "入队失败");
      const createdId = data.task_id || (data.tasks && data.tasks[0] && data.tasks[0].id);
      if (createdId && maskDataUrl) {
        ws.pendingMaskByTaskId.set(createdId, maskDataUrl);
      }
      showToast(`已加入队列：${taskLabel}`, "success");
      await pollQueueOnce();
    } catch (err) {
      showToast(err.message || "提交任务失败", "error");
    } finally {
      ws.isSubmitting = false;
      syncGenerateButton();
    }
  }

  async function pollQueueOnce() {
    try {
      const res = await fetch("/api/queue", { cache: "no-store" });
      if (!res.ok) return;
      const data = await res.json();
      const tasks = Array.isArray(data.tasks) ? data.tasks : [];
      ws.lastQueueTasks = tasks;

      for (const t of tasks) {
        if (t.status === "completed" && !ws.appliedCompletedIds.has(t.id)) {
          ws.appliedCompletedIds.add(t.id);
          if (ws.sessionId && t.session_id === ws.sessionId) {
            const submittedMask = ws.pendingMaskByTaskId.get(t.id) || null;
            ws.pendingMaskByTaskId.delete(t.id);
            ws.undoMaskStack.push(submittedMask);
            clearSelection(false);
            ws.maskHistory = [];
            await refreshCurrentProxy();
            resetWebSegForSession();
            if (t.telemetry) applyTelemetry(t.telemetry);
            showToast(`「${t.task_label}」完成！（不满意按 Ctrl+Z 撤销并自动恢复选区）`, "success");
          }
        }
      }
      renderQueue(tasks);
    } catch {}
  }

  function renderQueue(tasks) {
    const visible = tasks.filter((t) => !ws.hiddenTaskIds.has(t.id));
    $("queue-title").textContent = `任务队列 (${visible.length})`;
    const list = $("queue-list");

    if (!visible.length) {
      if (!list.querySelector(".queue-empty")) {
        list.innerHTML =
          '<div class="queue-empty"><span>在画布中使用左侧选区工具框选/涂抹，或直接输入指令</span><span>点击「运行 AI 生成」开始异步推理</span></div>';
      }
      return;
    }

    const emptyEl = list.querySelector(".queue-empty");
    if (emptyEl) emptyEl.remove();

    // Index existing cards by task id so completed cards keep their <img> DOM node (zero /api/proxy re-fetching!)
    const existingById = new Map();
    list.querySelectorAll(".queue-card[data-task-id]").forEach((el) => {
      existingById.set(el.dataset.taskId, el);
    });
    const visibleIds = new Set(visible.map((t) => String(t.id)));
    existingById.forEach((el, id) => {
      if (!visibleIds.has(id)) {
        el.remove();
        existingById.delete(id);
      }
    });

    visible.forEach((t, idx) => {
      const tid = String(t.id);
      const isMine = ws.sessionId && t.session_id === ws.sessionId;
      let card = existingById.get(tid);

      if (t.status === "queued" || t.status === "running") {
        const pct = clamp(Math.round((t.progress || 0) * 100), 5, 99);
        const elapsedSec = t.created_at_ms
          ? Math.max(0, Math.floor((Date.now() - t.created_at_ms) / 1000))
          : 0;
        let stageText = t.stage || (t.status === "queued" ? "排队等待中..." : "ComfyUI 执行中...");
        if (t.step != null && t.total_steps && !stageText.includes("/")) {
          stageText = `采样推理 ${t.step}/${t.total_steps} 步`;
        }
        const stageLine = stageText + (elapsedSec > 0 ? ` · ${elapsedSec}s` : "");

        if (card && card.dataset.kind === "active") {
          const pctEl = card.querySelector(".queue-pct");
          const stageEl = card.querySelector(".queue-stage");
          const fillEl = card.querySelector(".progress-fill");
          if (pctEl) pctEl.textContent = `${pct}%`;
          if (stageEl) {
            stageEl.textContent = stageLine;
            stageEl.title = stageLine;
          }
          if (fillEl) fillEl.style.width = `${pct}%`;
        } else {
          if (!card) {
            card = document.createElement("div");
            card.className = "queue-card";
            card.dataset.taskId = tid;
          }
          card.dataset.kind = "active";
          card.dataset.sig = "";
          const thumbHtml = `<span class="queue-ai-badge mono">${isMine ? "Web" : "PS"}</span>`;
          card.innerHTML =
            `<div class="queue-thumb-box">${thumbHtml}</div>` +
            `<div class="queue-info">` +
            `<div class="queue-row-top"><span class="queue-name">${escapeHtml(t.task_label)}</span><span class="queue-pct mono">${pct}%</span></div>` +
            `<div class="queue-stage" title="${escapeHtml(stageLine)}">${escapeHtml(stageLine)}</div>` +
            `<div class="progress-track"><div class="progress-fill" style="width:${pct}%"></div></div>` +
            `</div>` +
            `<div class="queue-actions"><button type="button" class="q-mini-btn danger btn-q-cancel">取消</button></div>`;
          card.querySelector(".btn-q-cancel").addEventListener("click", async () => {
            await fetch(`/api/queue/${encodeURIComponent(t.id)}/cancel`, { method: "POST" });
            showToast("已取消任务");
            pollQueueOnce();
          });
        }
      } else if (t.status === "completed") {
        const modeNote =
          t.telemetry && t.telemetry.scale_mode === "hd_vosr2"
            ? "已完成 · VOSR2高清"
            : isMine
            ? "已更新到画布"
            : "已完成 (PS 任务)";
        const sig = `completed|${t.updated_at_ms || 0}|${modeNote}`;
        if (!card || card.dataset.sig !== sig) {
          if (!card) {
            card = document.createElement("div");
            card.className = "queue-card";
            card.dataset.taskId = tid;
          }
          card.dataset.kind = "completed";
          card.dataset.sig = sig;
          const thumbHtml = `<img src="/api/proxy/${encodeURIComponent(t.session_id)}?t=${t.updated_at_ms || 0}" alt="" />`;
          card.innerHTML =
            `<div class="queue-thumb-box">${thumbHtml}</div>` +
            `<div class="queue-info">` +
            `<span class="queue-name">${escapeHtml(t.task_label)}</span>` +
            `<span class="badge-done">${modeNote}</span>` +
            `</div>` +
            `<div class="queue-actions"><button type="button" class="q-mini-btn close-x btn-q-del" title="从列表隐藏">×</button></div>`;
          card.querySelector(".btn-q-del").addEventListener("click", () => {
            ws.hiddenTaskIds.add(t.id);
            renderQueue(ws.lastQueueTasks);
          });
        }
      } else {
        const errMsg = t.status === "cancelled" ? "已取消" : t.error || "执行失败";
        const sig = `${t.status}|${errMsg}`;
        if (!card || card.dataset.sig !== sig) {
          if (!card) {
            card = document.createElement("div");
            card.className = "queue-card";
            card.dataset.taskId = tid;
          }
          card.dataset.kind = "error";
          card.dataset.sig = sig;
          const thumbHtml = `<span class="queue-ai-badge mono">${isMine ? "Web" : "PS"}</span>`;
          card.innerHTML =
            `<div class="queue-thumb-box">${thumbHtml}</div>` +
            `<div class="queue-info">` +
            `<span class="queue-name">${escapeHtml(t.task_label)}</span>` +
            `<span class="badge-err" title="${escapeHtml(errMsg)}">${escapeHtml(errMsg)}</span>` +
            `</div>` +
            `<div class="queue-actions">` +
            `<button type="button" class="q-mini-btn btn-q-retry">重试</button>` +
            `<button type="button" class="q-mini-btn close-x btn-q-del">×</button>` +
            `</div>`;
          card.querySelector(".btn-q-retry").addEventListener("click", async () => {
            ws.appliedCompletedIds.delete(t.id);
            await fetch(`/api/queue/${encodeURIComponent(t.id)}/retry`, { method: "POST" });
            showToast("已重新入队", "success");
            pollQueueOnce();
          });
          card.querySelector(".btn-q-del").addEventListener("click", () => {
            ws.hiddenTaskIds.add(t.id);
            renderQueue(ws.lastQueueTasks);
          });
        }
      }

      if (list.children[idx] !== card) {
        list.insertBefore(card, list.children[idx] || null);
      }
    });
  }

  // ==================== Unified Undo (Selection History -> Server Retouch History) ====================

  async function performUndo() {
    if (!ws.sessionId) return;
    // 1. If polygonal lasso is open, pop last vertex
    if (ws.polyPts.length > 0) {
      ws.polyPts.pop();
      redrawPreviewCanvas();
      return;
    }
    // 2. Undo local selection edit
    if (ws.maskHistory.length > 0) {
      const prev = ws.maskHistory.pop();
      maskBinCtx.putImageData(prev, 0, 0);
      ws.maskHidden = false;
      rebuildSelectionState();
      return;
    }
    // 3. Undo server-side AI retouch step & auto-restore its selection!
    if (ws.undoCount <= 0) {
      showToast("没有可撤销的历史记录");
      return;
    }
    try {
      const res = await fetch("/api/undo", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ session_id: ws.sessionId }),
      });
      const data = await res.json();
      if (!res.ok) throw new Error(data.error || "撤销失败");
      ws.undoCount = data.undo_count || 0;
      await refreshCurrentProxy();
      const prevMask = ws.undoMaskStack.pop();
      if (prevMask) {
        await restoreMaskFromDataUrl(prevMask);
        showToast("已撤销上一步修图并自动恢复原选区", "success");
      } else {
        showToast("已撤销上一步修图");
      }
      updateStatusBar();
      updateToolbarButtons();
    } catch (err) {
      showToast(err.message || "撤销失败", "error");
    }
  }

  // ==================== Reference Image Handling ====================

  function loadRefImageFile(file) {
    if (!file) return;
    const reader = new FileReader();
    reader.onload = async () => {
      try {
        const img = await loadImage(reader.result);
        ws.refImage = {
          dataUrl: reader.result,
          name: file.name,
          width: img.naturalWidth,
          height: img.naturalHeight,
        };
        $("ref-thumb").src = ws.refImage.dataUrl;
        $("ref-filename").textContent = file.name;
        $("ref-dim").textContent = `${img.naturalWidth}×${img.naturalHeight}`;
        $("ref-slot-empty").classList.add("hidden");
        $("ref-slot-filled").classList.remove("hidden");
        showToast(`已载入参考图：${file.name}`, "success");
      } catch {
        showToast("参考图解码失败", "error");
      }
    };
    reader.readAsDataURL(file);
  }

  function clearRefImage() {
    ws.refImage = null;
    $("ref-thumb").src = "";
    $("ref-slot-empty").classList.remove("hidden");
    $("ref-slot-filled").classList.add("hidden");
  }

  // ==================== Pointer Interaction (PS Marquee / Lasso / Poly / Brush / SAM) ====================

  function resolveEffectiveOp(e) {
    if (ws.tool === "eraser") return "sub";
    if (e.altKey) return "sub";
    if (e.shiftKey) return "add";
    if (ws.tool === "brush" && ws.selOp === "new") return "add";
    return ws.selOp;
  }

  function updateSelHud(clientX, clientY, x1, y1, x2, y2) {
    const hud = $("selHud");
    if (!ws.proxyWidth || !ws.proxyHeight) {
      hud.classList.add("hidden");
      return;
    }
    const rw = Math.round((Math.abs(x2 - x1) * ws.origWidth) / ws.proxyWidth);
    const rh = Math.round((Math.abs(y2 - y1) * ws.origHeight) / ws.proxyHeight);
    const rect = $("viewport").getBoundingClientRect();
    hud.textContent = `${rw} × ${rh} px`;
    hud.style.left = `${clientX - rect.left + 14}px`;
    hud.style.top = `${clientY - rect.top + 14}px`;
    hud.classList.remove("hidden");
  }

  function bindViewportEvents() {
    const vp = $("viewport");

    // Drag & drop image upload
    let dragDepth = 0;
    vp.addEventListener("dragenter", (e) => {
      e.preventDefault();
      dragDepth++;
      vp.classList.add("drag-over");
    });
    vp.addEventListener("dragover", (e) => e.preventDefault());
    vp.addEventListener("dragleave", (e) => {
      e.preventDefault();
      dragDepth = Math.max(0, dragDepth - 1);
      if (dragDepth === 0) vp.classList.remove("drag-over");
    });
    vp.addEventListener("drop", (e) => {
      e.preventDefault();
      dragDepth = 0;
      vp.classList.remove("drag-over");
      const file = e.dataTransfer && e.dataTransfer.files && e.dataTransfer.files[0];
      if (file) uploadFile(file);
    });

    vp.addEventListener("pointerenter", () => {
      ws.pointerInsideViewport = true;
      updateBrushCursorVisual();
    });
    vp.addEventListener("pointerleave", () => {
      ws.pointerInsideViewport = false;
      updateBrushCursorVisual();
    });

    vp.addEventListener("pointerdown", (e) => {
      if (!ws.sessionId) return;
      if (e.target.closest(".split-handle")) return;
      ws.lastPointerClientX = e.clientX;
      ws.lastPointerClientY = e.clientY;

      // Middle click or Space + Left click => Pan
      if (e.button === 1 || (ws.isSpaceDown && e.button === 0)) {
        e.preventDefault();
        ws.isPanning = true;
        ws.panStartX = e.clientX;
        ws.panStartY = e.clientY;
        ws.panOriginX = ws.panX;
        ws.panOriginY = ws.panY;
        vp.classList.add("panning-active");
        vp.setPointerCapture(e.pointerId);
        updateBrushCursorVisual();
        return;
      }

      if (e.button !== 0 || ws.isHoldingCompare || ws.isSamBusy) return;
      const pt = clientToImageCoords(e.clientX, e.clientY);
      if (ws.maskHidden) {
        ws.maskHidden = false;
        redrawMaskOverlay();
      }

      // SAM3 point-click
      if (ws.tool === "sam") {
        e.preventDefault();
        runSamPointClick(pt.x, pt.y, resolveEffectiveOp(e));
        return;
      }

      // Polygonal Lasso click vertices
      if (ws.tool === "poly") {
        e.preventDefault();
        if (ws.polyPts.length === 0) {
          ws.dragOp = resolveEffectiveOp(e);
          ws.polyPts = [pt];
          ws.polyCursor = pt;
          redrawPreviewCanvas();
          updateToolbarButtons();
          return;
        }
        const p0 = ws.polyPts[0];
        const snapDist = 11 / ws.zoom;
        if (ws.polyPts.length >= 3 && Math.hypot(pt.x - p0.x, pt.y - p0.y) <= snapDist) {
          commitPolygonSelection();
          return;
        }
        ws.polyPts.push(pt);
        ws.polyCursor = pt;
        redrawPreviewCanvas();
        return;
      }

      ws.isDragging = true;
      ws.dragOp = resolveEffectiveOp(e);
      vp.setPointerCapture(e.pointerId);

      if (ws.tool === "rect" || ws.tool === "sambox") {
        ws.dragRect = { x1: pt.x, y1: pt.y, x2: pt.x, y2: pt.y };
      } else if (ws.tool === "lasso") {
        ws.lassoPts = [pt];
      } else {
        ws.brushPts = [pt];
      }
      redrawPreviewCanvas();
    });

    vp.addEventListener("dblclick", (e) => {
      if (ws.tool === "poly" && ws.polyPts.length >= 3) {
        e.preventDefault();
        commitPolygonSelection();
      }
    });

    vp.addEventListener("pointermove", (e) => {
      ws.lastPointerClientX = e.clientX;
      ws.lastPointerClientY = e.clientY;

      if (ws.isPanning) {
        ws.panX = ws.panOriginX + (e.clientX - ws.panStartX);
        ws.panY = ws.panOriginY + (e.clientY - ws.panStartY);
        applyTransform();
        return;
      }

      const pt = clientToImageCoords(e.clientX, e.clientY);

      if (ws.tool === "poly" && ws.polyPts.length > 0) {
        ws.polyCursor = pt;
        redrawPreviewCanvas();
      }

      if (ws.isDragging) {
        if ((ws.tool === "rect" || ws.tool === "sambox") && ws.dragRect) {
          ws.dragRect.x2 = pt.x;
          ws.dragRect.y2 = pt.y;
          updateSelHud(e.clientX, e.clientY, ws.dragRect.x1, ws.dragRect.y1, pt.x, pt.y);
          redrawPreviewCanvas();
        } else if (ws.tool === "lasso") {
          const prev = ws.lassoPts[ws.lassoPts.length - 1];
          if (!prev || Math.hypot(pt.x - prev.x, pt.y - prev.y) >= 2 / ws.zoom) {
            ws.lassoPts.push(pt);
            redrawPreviewCanvas();
          }
        } else if (ws.tool === "brush" || ws.tool === "eraser") {
          if (e.shiftKey && ws.brushPts.length >= 1) {
            const origin = ws.brushPts[0];
            const dx = Math.abs(pt.x - origin.x);
            const dy = Math.abs(pt.y - origin.y);
            ws.brushPts = [origin, dx >= dy ? { x: pt.x, y: origin.y } : { x: origin.x, y: pt.y }];
          } else {
            ws.brushPts.push(pt);
          }
          redrawPreviewCanvas();
        }
      }

      updateBrushCursorVisual();
    });

    function finishPointer(e) {
      if (ws.isPanning) {
        ws.isPanning = false;
        vp.classList.remove("panning-active");
        try {
          vp.releasePointerCapture(e.pointerId);
        } catch {}
        updateBrushCursorVisual();
      }
      if (!ws.isDragging) return;
      ws.isDragging = false;
      $("selHud").classList.add("hidden");
      try {
        vp.releasePointerCapture(e.pointerId);
      } catch {}

      if (ws.tool === "sambox" && ws.dragRect) {
        const rx = Math.min(ws.dragRect.x1, ws.dragRect.x2);
        const ry = Math.min(ws.dragRect.y1, ws.dragRect.y2);
        const rw = Math.abs(ws.dragRect.x2 - ws.dragRect.x1);
        const rh = Math.abs(ws.dragRect.y2 - ws.dragRect.y1);
        ws.dragRect = null;
        redrawPreviewCanvas();
        if (rw >= 6 && rh >= 6) {
          runSamBoxDrag(rx, ry, rw, rh);
        }
      } else if (ws.tool === "rect" && ws.dragRect) {
        const rx = Math.min(ws.dragRect.x1, ws.dragRect.x2);
        const ry = Math.min(ws.dragRect.y1, ws.dragRect.y2);
        const rw = Math.abs(ws.dragRect.x2 - ws.dragRect.x1);
        const rh = Math.abs(ws.dragRect.y2 - ws.dragRect.y1);
        ws.dragRect = null;
        redrawPreviewCanvas();
        if (rw >= 2 && rh >= 2) {
          commitShapeToMask(ws.dragOp, (ctx) => ctx.fillRect(rx, ry, rw, rh));
        } else if (ws.dragOp === "new" && ws.hasSelection) {
          // Clicking empty canvas with Marquee (New mode) deselects, just like Photoshop!
          clearSelection(true);
        }
      } else if (ws.tool === "lasso") {
        const pts = ws.lassoPts.slice();
        ws.lassoPts = [];
        redrawPreviewCanvas();
        if (pts.length >= 3) {
          commitShapeToMask(ws.dragOp, (ctx) => {
            ctx.beginPath();
            ctx.moveTo(pts[0].x, pts[0].y);
            for (let i = 1; i < pts.length; i++) ctx.lineTo(pts[i].x, pts[i].y);
            ctx.closePath();
            ctx.fill();
          });
        } else if (ws.dragOp === "new" && ws.hasSelection) {
          clearSelection(true);
        }
      } else if (ws.tool === "brush" || ws.tool === "eraser") {
        const pts = ws.brushPts.slice();
        const sz = ws.brushSize;
        ws.brushPts = [];
        redrawPreviewCanvas();
        if (pts.length > 0) {
          commitShapeToMask(ws.dragOp, (ctx) => {
            ctx.lineCap = "round";
            ctx.lineJoin = "round";
            if (pts.length === 1) {
              ctx.beginPath();
              ctx.arc(pts[0].x, pts[0].y, sz / 2, 0, Math.PI * 2);
              ctx.fill();
            } else {
              ctx.lineWidth = sz;
              ctx.beginPath();
              ctx.moveTo(pts[0].x, pts[0].y);
              for (let i = 1; i < pts.length; i++) ctx.lineTo(pts[i].x, pts[i].y);
              ctx.stroke();
            }
          });
        }
      }
    }

    vp.addEventListener("pointerup", finishPointer);
    vp.addEventListener("pointercancel", finishPointer);

    // Wheel & Trackpad Pinch Zoom centered at cursor
    vp.addEventListener(
      "wheel",
      (e) => {
        if (!ws.sessionId) return;
        e.preventDefault();
        ws.lastPointerClientX = e.clientX;
        ws.lastPointerClientY = e.clientY;
        const sensitivity = e.ctrlKey ? 0.012 : 0.0018;
        const factor = Math.exp(-e.deltaY * sensitivity);
        zoomAtClientPoint(ws.zoom * factor, e.clientX, e.clientY);
      },
      { passive: false }
    );
  }

  // ==================== Event Bindings ====================

  function bindAllEvents() {
    bindViewportEvents();

    // File upload
    $("btnSelectFile").addEventListener("click", () => $("fileInput").click());
    $("btnUploadTop").addEventListener("click", () => $("fileInput").click());
    $("fileInput").addEventListener("change", (e) => {
      const f = e.target.files && e.target.files[0];
      if (f) uploadFile(f);
      $("fileInput").value = "";
    });

    // Top bar & toolbar controls
    $("btnUndo").addEventListener("click", performUndo);
    $("btnFitView").addEventListener("click", fitImageToViewport);
    $("btnZoom100").addEventListener("click", () => zoomToCenter(1.0));
    $("chkSplitCompare").addEventListener("change", () => {
      ws.splitEnabled = $("chkSplitCompare").checked;
      redrawBaseCanvas();
    });

    // Split compare handle drag
    $("splitHandle").addEventListener("pointerdown", (e) => {
      e.stopPropagation();
      ws.isDraggingSplit = true;
      $("splitHandle").setPointerCapture(e.pointerId);
      updateBrushCursorVisual();
    });
    $("splitHandle").addEventListener("pointermove", (e) => {
      if (!ws.isDraggingSplit || !ws.currentProxyImg) return;
      const pt = clientToImageCoords(e.clientX, e.clientY);
      ws.splitRatio = clamp(pt.x / $("baseCanvas").width, 0.02, 0.98);
      redrawBaseCanvas();
    });
    $("splitHandle").addEventListener("pointerup", (e) => {
      if (!ws.isDraggingSplit) return;
      ws.isDraggingSplit = false;
      $("splitHandle").releasePointerCapture(e.pointerId);
      updateBrushCursorVisual();
    });

    // Export full-res
    $("btnExportJpg").addEventListener("click", () => {
      if (ws.sessionId) window.location.href = `/api/export/${encodeURIComponent(ws.sessionId)}?format=jpg`;
    });
    $("btnExportPng").addEventListener("click", () => {
      if (ws.sessionId) window.location.href = `/api/export/${encodeURIComponent(ws.sessionId)}?format=png`;
    });

    // Left PS selection toolbar
    document.querySelectorAll("#psToolbar .ps-tool").forEach((b) => {
      b.addEventListener("click", () => setTool(b.dataset.tool));
    });
    document.querySelectorAll("#selOpGroup .sel-op-btn").forEach((b) => {
      b.addEventListener("click", () => setSelOp(b.dataset.op));
    });
    $("brushSizeSlider").addEventListener("input", () => {
      setBrushSize(parseInt($("brushSizeSlider").value, 10));
    });
    $("btnToggleQuickMask").addEventListener("click", () => {
      ws.quickMaskVisible = !ws.quickMaskVisible;
      $("btnToggleQuickMask").classList.toggle("active", ws.quickMaskVisible);
      redrawMaskOverlay();
      showToast(ws.quickMaskVisible ? "快速蒙版：红膜 + 蚂蚁线" : "纯选区视图：仅蚂蚁线");
    });
    $("btnInvertMask").addEventListener("click", invertSelection);
    $("btnClearMask").addEventListener("click", () => clearSelection(true));
    $("btnToggleMaskVis").addEventListener("click", () => {
      if (!ws.hasSelection) return;
      ws.maskHidden = !ws.maskHidden;
      redrawMaskOverlay();
      if (ws.maskHidden) {
        stopAntsLoop();
        antsCtx.clearRect(0, 0, antsCtx.canvas.width, antsCtx.canvas.height);
      } else {
        startAntsLoop();
      }
    });
    $("btnRestoreMask").addEventListener("click", async () => {
      if (ws.lastMaskDataUrl) {
        await restoreMaskFromDataUrl(ws.lastMaskDataUrl);
        showToast("已恢复上次选区", "success");
      }
    });

    // Right Panel Header
    $("btn-refresh-sync").addEventListener("click", async () => {
      await Promise.all([checkHealth(true), pullUiSyncFromServer(false), pollQueueOnce()]);
    });
    $("btn-open-settings").addEventListener("click", () => {
      syncSettingsUI();
      $("view-main").classList.add("hidden");
      $("view-settings").classList.remove("hidden");
      checkHealth(false);
    });
    $("btn-settings-back").addEventListener("click", () => {
      $("view-settings").classList.add("hidden");
      $("view-main").classList.remove("hidden");
    });

    // Mode Tabs (标准精修 / 自由编辑 / 智能选区)
    $("tab-standard").addEventListener("click", () => switchTab("standard"));
    $("tab-freeform").addEventListener("click", () => switchTab("freeform"));
    if ($("tab-seg")) $("tab-seg").addEventListener("click", () => switchTab("seg"));

    // Web SAM 3.1 智能选区 Events
    const segSync = $("web-seg-btn-sync");
    if (segSync) segSync.addEventListener("click", () => ensureWebSegPrepared(true).catch((e) => showToast(e.message, "error")));
    const segInc = $("web-seg-add-inc");
    const segExc = $("web-seg-add-exc");
    const segInp = $("web-seg-input");
    const submitWebSegTerm = (asExc) => {
      if (!segInp) return;
      const raw = segInp.value.trim();
      if (!raw) {
        showToast("请输入道具、背景或穿帮词（如：桌布、圣诞树、电线）", "error");
        segInp.focus();
        return;
      }
      const parts = raw.split(/[,，、;；]+/).map((s) => s.trim()).filter(Boolean);
      segInp.value = "";
      parts.forEach((p) => {
        if (asExc) {
          webSeg.include = webSeg.include.filter((x) => x !== p);
          if (!webSeg.exclude.includes(p)) webSeg.exclude.push(p);
        } else {
          webSeg.exclude = webSeg.exclude.filter((x) => x !== p);
          if (!webSeg.include.includes(p)) webSeg.include.push(p);
        }
      });
      renderWebSegUi();
      webSegQueryTerms(false);
    };
    if (segInc) segInc.addEventListener("click", () => submitWebSegTerm(false));
    if (segExc) segExc.addEventListener("click", () => submitWebSegTerm(true));
    if (segInp) {
      segInp.addEventListener("keydown", (ev) => {
        if (ev.key === "Enter") {
          ev.preventDefault();
          submitWebSegTerm(Boolean(ev.altKey || ev.shiftKey));
        }
      });
    }
    const segToolPt = $("web-seg-tool-point");
    const segToolBx = $("web-seg-tool-box");
    const segNewObj = $("web-seg-new-obj");
    if (segToolPt) segToolPt.addEventListener("click", () => setTool("sam"));
    if (segToolBx) segToolBx.addEventListener("click", () => setTool("sambox"));
    if (segNewObj) {
      segNewObj.addEventListener("click", () => {
        if (!webSeg.posPoints.length) {
          showToast("当前物体尚未打点，可直接继续点选或拉框");
          return;
        }
        webSeg.pointSeq += 1;
        webSeg.activePointChannel = `点选${webSeg.pointSeq}`;
        webSeg.posPoints = [];
        webSeg.negPoints = [];
        renderWebSegUi();
        setWebSegStatus("ready", `已锁定上一物体，请点选「${webSeg.activePointChannel}」`);
      });
    }
    const segInv = $("web-seg-invert");
    if (segInv) {
      segInv.addEventListener("click", () => {
        webSeg.invert = !webSeg.invert;
        renderWebSegUi();
        if (webSeg.docId && webSeg.include.length) composeWebSegToCanvas();
      });
    }
    const segClr = $("web-seg-clear");
    if (segClr) {
      segClr.addEventListener("click", () => {
        webSeg.include = [];
        webSeg.exclude = [];
        webSeg.posPoints = [];
        webSeg.negPoints = [];
        webSeg.pointSeq = 1;
        webSeg.activePointChannel = "点选1";
        webSeg.boxSeq = 0;
        webSeg.invert = false;
        renderWebSegUi();
        clearSelection(false);
      });
    }
    const segExp = $("web-seg-expand");
    if (segExp) {
      segExp.addEventListener("input", () => {
        webSeg.expandPx = parseInt(segExp.value, 10) || 0;
        if ($("web-seg-val-expand")) $("web-seg-val-expand").textContent = `${webSeg.expandPx > 0 ? "+" : ""}${webSeg.expandPx}px`;
        if (webSeg.docId && webSeg.include.length) scheduleWebSegCompose();
      });
    }
    const segFea = $("web-seg-feather");
    if (segFea) {
      segFea.addEventListener("input", () => {
        webSeg.featherPx = parseFloat(segFea.value) || 0;
        if ($("web-seg-val-feather")) $("web-seg-val-feather").textContent = `${webSeg.featherPx}px`;
        if (webSeg.docId && webSeg.include.length) scheduleWebSegCompose();
      });
    }
    const segFill = $("web-seg-fill-holes");
    if (segFill) {
      segFill.addEventListener("change", () => {
        webSeg.fillHoles = Boolean(segFill.checked);
        if (webSeg.docId && webSeg.include.length) composeWebSegToCanvas();
      });
    }
    const segVit = $("web-seg-vitmatte");
    if (segVit) {
      segVit.addEventListener("change", () => {
        webSeg.useVitmatte = Boolean(segVit.checked);
        if (webSeg.docId && webSeg.include.length) webSegQueryTerms(true);
      });
    }
    const segErase = $("web-seg-send-erase");
    const segRepair = $("web-seg-send-repair");
    if (segErase) segErase.addEventListener("click", () => webSegHandoff("erase"));
    if (segRepair) segRepair.addEventListener("click", () => webSegHandoff("repair"));

    $("viewport").addEventListener("contextmenu", (ev) => {
      if (ws.sessionId && ws.tool === "sam" && !ws.isSamBusy) {
        ev.preventDefault();
        const pt = clientToImageCoords(ev.clientX, ev.clientY);
        runSamPointClick(pt.x, pt.y, "sub");
      }
    });

    // Inputs & Quick Pills
    $("input-tweak").addEventListener("input", syncGenerateButton);
    $("textarea-prompt").addEventListener("input", syncGenerateButton);
    $("btn-clear-prompt").addEventListener("click", () => {
      $("textarea-prompt").value = "";
      syncGenerateButton();
    });
    document.querySelectorAll(".quick-pill").forEach((pill) => {
      pill.addEventListener("click", () => {
        const text = pill.dataset.pill || "";
        const ta = $("textarea-prompt");
        ta.value = ta.value.trim() ? `${ta.value.trim()}，${text}` : text;
        if (text.includes("黑白") && ui.colorRestore) {
          ui.colorRestore = false;
          $("chk-color-restore").checked = false;
          saveUiState();
          showToast("已自动关闭「颜色还原」以便黑白上色");
        }
        syncGenerateButton();
      });
    });

    // Reference Image Upload & Drag/Drop
    $("ref-slot-empty").addEventListener("click", () => $("refFileInput").click());
    $("btn-ref-upload").addEventListener("click", (e) => {
      e.stopPropagation();
      $("refFileInput").click();
    });
    $("btn-ref-clear").addEventListener("click", clearRefImage);
    $("refFileInput").addEventListener("change", (e) => {
      const f = e.target.files && e.target.files[0];
      if (f) loadRefImageFile(f);
      $("refFileInput").value = "";
    });
    $("ref-slot-empty").addEventListener("dragover", (e) => {
      e.preventDefault();
      $("ref-slot-empty").classList.add("drag-over");
    });
    $("ref-slot-empty").addEventListener("dragleave", () => {
      $("ref-slot-empty").classList.remove("drag-over");
    });
    $("ref-slot-empty").addEventListener("drop", (e) => {
      e.preventDefault();
      e.stopPropagation();
      $("ref-slot-empty").classList.remove("drag-over");
      const f = e.dataTransfer && e.dataTransfer.files && e.dataTransfer.files[0];
      if (f) loadRefImageFile(f);
    });

    // Dynamic LoRA Strength Slider (Remove LoRA <-> Consistency Lock)
    const loraSlider = $("slider-lora-strength");
    loraSlider.addEventListener("pointerdown", () => (ws.isInteractingSlider = true));
    loraSlider.addEventListener("pointerup", () => (ws.isInteractingSlider = false));
    loraSlider.addEventListener("input", () => {
      const v = clamp(Math.round(Number(loraSlider.value) || 0), 0, 100);
      if (isCurrentModeErase()) {
        ui.eraseStrength = v;
        $("val-lora-strength").textContent = `${v}%`;
      } else {
        ui.consistencyLock = v;
        $("val-lora-strength").textContent = v === 0 ? "关闭" : `${v}%`;
      }
      saveUiState();
    });

    // Feather Slider
    const featherSlider = $("slider-feather");
    featherSlider.addEventListener("pointerdown", () => (ws.isInteractingSlider = true));
    featherSlider.addEventListener("pointerup", () => (ws.isInteractingSlider = false));
    featherSlider.addEventListener("input", () => {
      ui.featherPx = clamp(Math.round(Number(featherSlider.value) || 0), 0, 50);
      $("val-feather").textContent = `${ui.featherPx}px`;
      saveUiState();
    });

    // Mode Fast / Precision & Color Restore
    document.querySelectorAll("[data-mode]").forEach((btn) => {
      btn.addEventListener("click", () => {
        ui.mode = btn.dataset.mode === "precision" ? "precision" : "fast";
        document.querySelectorAll("[data-mode]").forEach((b) => {
          b.classList.toggle("active", b.dataset.mode === ui.mode);
        });
        saveUiState();
      });
    });
    $("chk-color-restore").addEventListener("change", () => {
      ui.colorRestore = $("chk-color-restore").checked;
      saveUiState();
    });

    // Generate & Queue Clear
    $("btn-generate").addEventListener("click", handleGenerate);
    $("btn-clear-queue").addEventListener("click", async () => {
      try {
        await fetch("/api/queue/clear", { method: "POST" });
        ws.hiddenTaskIds.clear();
        pollQueueOnce();
        showToast("已清空已完成任务");
      } catch {}
    });

    // Settings Controls
    document.querySelectorAll("[data-engine]").forEach((btn) => {
      btn.addEventListener("click", () => {
        ui.eraseEngine = btn.dataset.engine === "pruna" ? "pruna" : "goohai";
        document.querySelectorAll("[data-engine]").forEach((b) => {
          b.classList.toggle("active", b.dataset.engine === ui.eraseEngine);
        });
      });
    });
    $("slider-context").addEventListener("input", () => {
      ui.contextMultiplier = Number((Number($("slider-context").value) / 10).toFixed(1));
      $("val-context").textContent = `${ui.contextMultiplier.toFixed(1)}x`;
      renderSelectionPill();
    });
    $("slider-max-infer").addEventListener("input", () => {
      ui.maxInferSize = clamp(
        Math.round(Number($("slider-max-infer").value) / 32) * 32,
        768,
        2560
      );
      $("val-max-infer").textContent = `${ui.maxInferSize}px`;
      document.querySelectorAll("[data-infer-preset]").forEach((c) => {
        c.classList.toggle("active", Number(c.dataset.inferPreset) === ui.maxInferSize);
      });
      renderSelectionPill();
    });
    document.querySelectorAll("[data-infer-preset]").forEach((chip) => {
      chip.addEventListener("click", () => {
        ui.maxInferSize = Number(chip.dataset.inferPreset) || 1536;
        $("slider-max-infer").value = String(ui.maxInferSize);
        $("val-max-infer").textContent = `${ui.maxInferSize}px`;
        document.querySelectorAll("[data-infer-preset]").forEach((c) => {
          c.classList.toggle("active", Number(c.dataset.inferPreset) === ui.maxInferSize);
        });
        renderSelectionPill();
      });
    });
    $("toggle-fill-holes").addEventListener("click", () => {
      ui.fillMaskHoles = !ui.fillMaskHoles;
      $("toggle-fill-holes").setAttribute("aria-checked", String(ui.fillMaskHoles));
    });

    // Template Editor (Add / Edit / Reset / Delete -> Syncs with PS!)
    $("select-template").addEventListener("change", syncTemplateEditor);
    $("textarea-template").addEventListener("input", () => {
      const id = $("select-template").value;
      const p = ui.presets.find((x) => x.id === id);
      if (p) p.template = $("textarea-template").value;
    });
    $("btn-add-preset-toggle").addEventListener("click", () => {
      $("new-preset-row").classList.remove("hidden");
      $("input-new-preset-name").value = "";
      $("input-new-preset-name").focus();
    });
    $("btn-cancel-add-preset").addEventListener("click", () => {
      $("new-preset-row").classList.add("hidden");
    });
    $("btn-confirm-add-preset").addEventListener("click", () => {
      const name = $("input-new-preset-name").value.trim();
      if (!name) {
        showToast("请输入预设名称", "error");
        return;
      }
      const id = "custom_" + Date.now().toString(36);
      ui.presets.push({
        id,
        name,
        icon: "spark",
        taskType: "local_edit",
        builtin: false,
        template: `对选区执行「${name}」，保持自然光影与周围质感一致{tweak}`,
      });
      $("new-preset-row").classList.add("hidden");
      populateTemplateSelect();
      $("select-template").value = id;
      syncTemplateEditor();
      renderPresetGrid();
      saveUiState();
      showToast(`已新增预设「${name}」并同步到 PS`, "success");
    });
    $("btn-reset-template").addEventListener("click", () => {
      const id = $("select-template").value;
      const def = DEFAULT_PRESETS.find((x) => x.id === id);
      const cur = ui.presets.find((x) => x.id === id);
      if (def && cur) {
        cur.template = def.template;
        syncTemplateEditor();
        saveUiState();
        showToast("已恢复该预设默认模板");
      } else {
        showToast("自定义预设无内置默认模板");
      }
    });
    $("btn-delete-custom-preset").addEventListener("click", () => {
      const id = $("select-template").value;
      const idx = ui.presets.findIndex((x) => x.id === id && !x.builtin);
      if (idx < 0) return;
      const removed = ui.presets.splice(idx, 1)[0];
      if (ui.activePresetId === id) ui.activePresetId = ui.presets[0].id;
      populateTemplateSelect();
      renderPresetGrid();
      saveUiState();
      showToast(`已删除预设「${removed.name}」并同步`);
    });

    $("btn-save-settings").addEventListener("click", () => {
      ui.hdRestore = $("chk-hd-restore").checked;
      ui.preserveGrain = $("chk-preserve-grain").checked;
      saveUiState(false);
      renderPresetGrid();
      renderSelectionPill();
      $("view-settings").classList.add("hidden");
      $("view-main").classList.remove("hidden");
      showToast("设置已保存并同步到多端", "success");
    });

    // ==================== Photoshop-Grade Keyboard Shortcuts ====================
    function isTyping(target) {
      if (!target) return false;
      const tag = target.tagName;
      return tag === "TEXTAREA" || tag === "INPUT" || tag === "SELECT" || target.isContentEditable;
    }

    window.addEventListener("keydown", (e) => {
      const mod = e.metaKey || e.ctrlKey;
      const k = e.key.toLowerCase();

      // Alt+G or Ctrl+Enter => Run AI Generate (exact PS Lite shortcut!)
      if ((e.altKey && k === "g") || (mod && e.key === "Enter")) {
        e.preventDefault();
        handleGenerate();
        return;
      }

      // Ctrl+Z => Undo
      if (mod && k === "z" && !e.shiftKey && !isTyping(e.target)) {
        e.preventDefault();
        performUndo();
        return;
      }

      // Ctrl+D => Deselect (exact PS!)
      if (mod && k === "d" && !isTyping(e.target)) {
        e.preventDefault();
        clearSelection(true);
        return;
      }

      // Ctrl+Shift+I => Invert Selection (exact PS!)
      if (mod && e.shiftKey && k === "i" && !isTyping(e.target)) {
        e.preventDefault();
        invertSelection();
        return;
      }

      // Ctrl+0 => Fit View, Ctrl+1 => 100% (exact PS!)
      if (mod && e.key === "0") {
        e.preventDefault();
        fitImageToViewport();
        return;
      }
      if (mod && e.key === "1") {
        e.preventDefault();
        zoomToCenter(1.0);
        return;
      }

      if (isTyping(e.target)) return;

      // Space => Pan
      if (e.code === "Space") {
        e.preventDefault();
        if (!ws.isSpaceDown) {
          ws.isSpaceDown = true;
          $("viewport").classList.add("panning");
          updateBrushCursorVisual();
        }
        return;
      }

      // PS Tool Shortcuts (M / L / P / B / W / E)
      if (!mod && !e.altKey) {
        if (k === "m") { e.preventDefault(); setTool("rect"); return; }
        if (k === "l") { e.preventDefault(); setTool("lasso"); return; }
        if (k === "p") { e.preventDefault(); setTool("poly"); return; }
        if (k === "b") { e.preventDefault(); setTool("brush"); return; }
        if (k === "w") { e.preventDefault(); setTool("sam"); return; }
        if (k === "s") { e.preventDefault(); setTool("sambox"); return; }
        if (k === "e") { e.preventDefault(); setTool("eraser"); return; }
        if (k === "q") {
          e.preventDefault();
          $("btnToggleQuickMask").click();
          return;
        }
        if (k === "h") {
          e.preventDefault();
          $("btnToggleMaskVis").click();
          return;
        }
      }

      // [ / ] Brush resize
      if (e.key === "[") {
        e.preventDefault();
        setBrushSize(ws.brushSize - (ws.brushSize > 40 ? 8 : 4));
        return;
      }
      if (e.key === "]") {
        e.preventDefault();
        setBrushSize(ws.brushSize + (ws.brushSize >= 40 ? 8 : 4));
        return;
      }

      // Hold ` => Compare original
      if (e.code === "Backquote") {
        e.preventDefault();
        if (ws.sessionId && !ws.isHoldingCompare) {
          ws.isHoldingCompare = true;
          $("compareBanner").classList.remove("hidden");
          redrawBaseCanvas();
          redrawMaskOverlay();
          stopAntsLoop();
          antsCtx.clearRect(0, 0, antsCtx.canvas.width, antsCtx.canvas.height);
          updateBrushCursorVisual();
        }
        return;
      }

      // Backspace while drawing polygonal lasso => pop last vertex
      if (e.key === "Backspace" && ws.polyPts.length > 0) {
        e.preventDefault();
        ws.polyPts.pop();
        redrawPreviewCanvas();
        return;
      }

      // Enter => close polygonal lasso if open, else submit generate
      if (e.key === "Enter") {
        e.preventDefault();
        if (ws.polyPts.length >= 3) {
          commitPolygonSelection();
        } else {
          handleGenerate();
        }
        return;
      }

      // Esc => cancel polygon or clear selection
      if (e.key === "Escape") {
        e.preventDefault();
        clearSelection(true);
      }
    });

    window.addEventListener("keyup", (e) => {
      if (e.code === "Space") {
        ws.isSpaceDown = false;
        $("viewport").classList.remove("panning");
        updateBrushCursorVisual();
      }
      if (e.code === "Backquote" && ws.isHoldingCompare) {
        ws.isHoldingCompare = false;
        $("compareBanner").classList.add("hidden");
        redrawBaseCanvas();
        redrawMaskOverlay();
        if (ws.hasSelection && !ws.maskHidden) startAntsLoop();
        updateBrushCursorVisual();
      }
    });

    window.addEventListener("blur", () => {
      ws.isSpaceDown = false;
      ws.isPanning = false;
      $("viewport").classList.remove("panning", "panning-active");
      if (ws.isHoldingCompare) {
        ws.isHoldingCompare = false;
        $("compareBanner").classList.add("hidden");
        redrawBaseCanvas();
        redrawMaskOverlay();
        if (ws.hasSelection && !ws.maskHidden) startAntsLoop();
      }
    });

    window.addEventListener("focus", () => {
      pullUiSyncFromServer(false);
    });
  }

  // ==================== Init ====================

  function init() {
    applyUiToDOM();
    renderWebSegUi();
    setTool("rect");
    setSelOp("new");
    setBrushSize(48);
    bindAllEvents();
    checkHealth(false);
    pullUiSyncFromServer(true);
    pollQueueOnce();

    // Adaptive queue polling (200ms running, 1800ms idle)
    async function queueLoop() {
      await pollQueueOnce();
      const active = ws.lastQueueTasks.some((t) => t.status === "queued" || t.status === "running");
      setTimeout(queueLoop, active ? 200 : 1800);
    }
    setTimeout(queueLoop, 600);

    // Live multi-client UI sync with PS Lite (every 3s while main panel is open)
    setInterval(() => {
      if ($("view-settings").classList.contains("hidden")) {
        pullUiSyncFromServer(false);
      }
    }, 3000);

    setInterval(() => checkHealth(false), 12000);
  }

  init();
})();
