/* ComfyPS Studio - Rust Backend API Client */
(function (global) {
  const STORAGE_URL_KEY = 'comfyps_rust_base_url';

  function detectDefaultBaseUrl() {
    try {
      const saved = localStorage.getItem(STORAGE_URL_KEY);
      if (saved && /^https?:\/\//i.test(saved)) return saved.replace(/\/+$/, '');
    } catch (_) {}
    if (typeof window !== 'undefined' && window.location && /^https?:$/i.test(window.location.protocol)) {
      return window.location.origin.replace(/\/+$/, '');
    }
    return 'http://127.0.0.1:3000';
  }

  let baseUrl = detectDefaultBaseUrl();

  function getBaseUrl() {
    return baseUrl;
  }

  function setBaseUrl(url) {
    if (!url) return;
    baseUrl = url.trim().replace(/\/+$/, '');
    try { localStorage.setItem(STORAGE_URL_KEY, baseUrl); } catch (_) {}
  }

  function fullUrl(path) {
    if (!path) return baseUrl;
    if (/^https?:\/\//i.test(path) || path.startsWith('data:') || path.startsWith('blob:')) return path;
    return baseUrl + (path.startsWith('/') ? path : '/' + path);
  }

  async function reqJson(path, options) {
    const resp = await fetch(fullUrl(path), options);
    const data = await resp.json().catch(() => ({}));
    if (!resp.ok) {
      throw new Error(data.error || ('HTTP ' + resp.status));
    }
    return data;
  }

  async function health() {
    return reqJson('/api/health');
  }

  async function testBackend() {
    return reqJson('/api/backend/test', { method: 'POST' });
  }

  async function uploadImage(blob, filename) {
    const form = new FormData();
    form.append('image', blob, filename || 'photo.png');
    return reqJson('/api/upload', { method: 'POST', body: form });
  }

  function proxyUrl(sessionId) {
    return fullUrl('/api/proxy/' + encodeURIComponent(sessionId) + '?t=' + Date.now());
  }

  function originalUrl(sessionId) {
    return fullUrl('/api/original/' + encodeURIComponent(sessionId));
  }

  async function fgMask(payload) {
    return reqJson('/api/fg-mask', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(payload)
    });
  }

  async function skinMask(sessionId) {
    return reqJson('/api/skin-mask', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ session_id: sessionId })
    });
  }

  async function refineMask(payload) {
    return reqJson('/api/mask/refine', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(payload)
    });
  }

  async function saveSessionMask(sessionId, maskBase64) {
    return reqJson('/api/session/' + encodeURIComponent(sessionId) + '/mask', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ mask_base64: maskBase64 })
    });
  }

  async function getSessionMask(sessionId) {
    return reqJson('/api/session/' + encodeURIComponent(sessionId) + '/mask');
  }

  async function samClick(sessionId, x, y) {
    return reqJson('/api/sam-click', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ session_id: sessionId, x: Math.round(x), y: Math.round(y) })
    });
  }

  async function submitErase(payload) {
    return reqJson('/api/erase', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(payload)
    });
  }

  async function pollJob(jobId) {
    return reqJson('/api/jobs/' + encodeURIComponent(jobId));
  }

  async function cancelJob(jobId) {
    return reqJson('/api/jobs/' + encodeURIComponent(jobId) + '/cancel', { method: 'POST' });
  }

  async function undo(sessionId) {
    return reqJson('/api/undo', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ session_id: sessionId })
    });
  }

  async function redo(sessionId) {
    return reqJson('/api/redo', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ session_id: sessionId })
    });
  }

  async function exportImageBuffer(sessionId, format) {
    const resp = await fetch(fullUrl('/api/export/' + encodeURIComponent(sessionId) + '?format=' + encodeURIComponent(format || 'png')));
    if (!resp.ok) throw new Error('导出全尺寸图像失败 (HTTP ' + resp.status + ')');
    return resp.arrayBuffer();
  }

  // ---- Color Grading ----
  async function distillRef(sessionId, sampleId) {
    return reqJson('/api/color-grade/distill-ref', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ session_id: sessionId, sample_id: sampleId })
    });
  }

  async function distillMing(sessionId, sampleId, params) {
    return reqJson('/api/color-grade/distill-ming', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(Object.assign({ session_id: sessionId, sample_id: sampleId }, params || {}))
    });
  }

  async function colorPreviewBlob(payload) {
    const resp = await fetch(fullUrl('/api/color-grade/preview'), {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(payload)
    });
    if (!resp.ok) {
      const err = await resp.json().catch(() => ({}));
      throw new Error(err.error || ('预览失败 HTTP ' + resp.status));
    }
    return resp.blob();
  }

  async function colorApply(payload) {
    return reqJson('/api/color-grade/apply', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(payload)
    });
  }

  async function exportCubeLutText(sessionId, strength, algo) {
    const q = new URLSearchParams({ strength: String(strength != null ? strength : 1.0) });
    if (algo) q.set('algo', algo);
    const resp = await fetch(fullUrl('/api/color-grade/lut/' + encodeURIComponent(sessionId) + '?' + q.toString()));
    if (!resp.ok) {
      const err = await resp.json().catch(() => ({}));
      throw new Error(err.error || ('导出 LUT 失败 HTTP ' + resp.status));
    }
    return resp.text();
  }

  // ---- Queue ----
  async function getQueue() {
    return reqJson('/api/queue');
  }

  async function enqueueTask(specOrBatch) {
    return reqJson('/api/queue/enqueue', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(specOrBatch)
    });
  }

  async function cancelQueueTask(taskId) {
    return reqJson('/api/queue/' + encodeURIComponent(taskId) + '/cancel', { method: 'POST' });
  }

  async function retryQueueTask(taskId) {
    return reqJson('/api/queue/' + encodeURIComponent(taskId) + '/retry', { method: 'POST' });
  }

  async function clearQueue() {
    return reqJson('/api/queue/clear', { method: 'POST' });
  }

  // ---- Samples ----
  async function listSamples(params) {
    const q = new URLSearchParams();
    if (params && params.category) q.set('category', params.category);
    if (params && params.scene) q.set('scene', params.scene);
    if (params && params.q) q.set('q', params.q);
    const qs = q.toString();
    return reqJson('/api/samples' + (qs ? '?' + qs : ''));
  }

  async function addSample(payload) {
    return reqJson('/api/samples', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(payload)
    });
  }

  async function updateSample(id, patch) {
    return reqJson('/api/samples/' + encodeURIComponent(id), {
      method: 'PATCH',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(patch)
    });
  }

  async function deleteSample(id) {
    return reqJson('/api/samples/' + encodeURIComponent(id), { method: 'DELETE' });
  }

  async function syncSamples() {
    return reqJson('/api/samples/sync', { method: 'POST' });
  }

  async function predictSamples(sessionId) {
    return reqJson('/api/samples/predict', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ session_id: sessionId })
    });
  }

  // ---- Settings & Presets & Cache ----
  async function getSettings() {
    return reqJson('/api/settings');
  }

  async function saveSettings(settings) {
    return reqJson('/api/settings', {
      method: 'PUT',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(settings)
    });
  }

  async function addPreset(preset) {
    return reqJson('/api/presets', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(preset)
    });
  }

  async function deletePreset(id) {
    return reqJson('/api/presets/' + encodeURIComponent(id), { method: 'DELETE' });
  }

  async function getCacheStats() {
    return reqJson('/api/cache/stats');
  }

  async function clearCache() {
    return reqJson('/api/cache/clear', { method: 'POST' });
  }

  global.ComfyAPI = {
    getBaseUrl,
    setBaseUrl,
    fullUrl,
    health,
    testBackend,
    uploadImage,
    proxyUrl,
    originalUrl,
    fgMask,
    skinMask,
    refineMask,
    saveSessionMask,
    getSessionMask,
    samClick,
    submitErase,
    pollJob,
    cancelJob,
    undo,
    redo,
    exportImageBuffer,
    distillRef,
    distillMing,
    colorPreviewBlob,
    colorApply,
    exportCubeLutText,
    getQueue,
    enqueueTask,
    cancelQueueTask,
    retryQueueTask,
    clearQueue,
    listSamples,
    addSample,
    updateSample,
    deleteSample,
    syncSamples,
    predictSamples,
    getSettings,
    saveSettings,
    addPreset,
    deletePreset,
    getCacheStats,
    clearCache
  };
})(window);
