/* Qwen AI Retouch Lite - Rust Gateway API Client */
(function (global) {
  function defaultBaseUrl() {
    try {
      const saved = localStorage.getItem('qwen_lite_gateway_url');
      if (saved && saved.trim()) return saved.trim().replace(/\/+$/, '');
    } catch (_) {}
    if (typeof window !== 'undefined' && window.location && window.location.protocol.startsWith('http')) {
      return window.location.origin.replace(/\/+$/, '');
    }
    return 'http://127.0.0.1:3000';
  }

  let baseUrl = defaultBaseUrl();

  function setBaseUrl(url) {
    if (!url || !String(url).trim()) return;
    baseUrl = String(url).trim().replace(/\/+$/, '');
    try {
      localStorage.setItem('qwen_lite_gateway_url', baseUrl);
    } catch (_) {}
  }

  function getBaseUrl() {
    return baseUrl;
  }

  function absUrl(path) {
    if (!path) return baseUrl;
    if (/^https?:\/\//i.test(path)) return path;
    return baseUrl + (path.startsWith('/') ? path : '/' + path);
  }

  async function reqJson(path, options) {
    const resp = await fetch(absUrl(path), options);
    const text = await resp.text();
    let data = {};
    try {
      data = text ? JSON.parse(text) : {};
    } catch (_) {
      data = { error: text };
    }
    if (!resp.ok) {
      throw new Error(data.error || ('请求失败 (' + resp.status + ')'));
    }
    return data;
  }

  function sendLog(level, message, detail) {
    try {
      fetch(absUrl('/api/client-log'), {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          level: String(level || 'INFO'),
          source: 'ps-uxp-lite',
          message: String(message || ''),
          detail: detail ? String(detail) : undefined
        })
      }).catch(function () {});
    } catch (_) {}
  }

  async function health() {
    return reqJson('/api/health', { method: 'GET' });
  }

  async function uploadImage(buffer, filename, mime) {
    const fd = new FormData();
    const blob = new Blob([buffer], { type: mime || 'image/png' });
    fd.append('file', blob, filename || 'ps_doc.png');
    return reqJson('/api/upload', { method: 'POST', body: fd });
  }

  /**
   * Zero-encode raw 8-bit chunky RGB/RGBA pixel upload from PS UXP `ps.imaging.getPixels`.
   * Uses `FormData` + `Blob` (100% compatible with Adobe UXP's `fetch` engine, which rejects bare ArrayBuffer).
   */
  async function uploadRawPixels(rawBytes, width, height, components) {
    const comps = components || 4;
    const bodyBuf = (rawBytes instanceof Uint8Array)
      ? rawBytes.buffer.slice(rawBytes.byteOffset, rawBytes.byteOffset + rawBytes.byteLength)
      : rawBytes;
    const fd = new FormData();
    fd.append('file', new Blob([bodyBuf], { type: 'application/octet-stream' }), 'patch.raw');
    const qs = '?width=' + encodeURIComponent(width)
      + '&height=' + encodeURIComponent(height)
      + '&components=' + encodeURIComponent(comps);
    return reqJson('/api/upload-raw' + qs, {
      method: 'POST',
      body: fd
    });
  }

  async function enqueueTask(spec) {
    return reqJson('/api/queue/enqueue', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(spec)
    });
  }

  async function getQueue() {
    return reqJson('/api/queue', { method: 'GET' });
  }

  async function cancelTask(taskId) {
    return reqJson('/api/queue/' + encodeURIComponent(taskId) + '/cancel', { method: 'POST' });
  }

  async function retryTask(taskId) {
    return reqJson('/api/queue/' + encodeURIComponent(taskId) + '/retry', { method: 'POST' });
  }

  async function clearQueue() {
    return reqJson('/api/queue/clear', { method: 'POST' });
  }

  async function exportResultBuffer(sessionId, format) {
    const fmt = format || 'png';
    const resp = await fetch(absUrl('/api/export/' + encodeURIComponent(sessionId) + '?format=' + encodeURIComponent(fmt)));
    if (!resp.ok) throw new Error('导出结果失败 (' + resp.status + ')');
    return resp.arrayBuffer();
  }

  /**
   * Zero-decode raw 8-bit RGBA patch download for PS UXP `ps.imaging.putPixels`.
   * Optionally passes `target_w` & `target_h` so Rust Lanczos3-resizes to exact 1:1 document coordinates.
   * Returns `{ width, height, components, rgba: Uint8Array }`.
   */
  async function exportRawPatch(sessionId, mode, targetW, targetH) {
    const m = mode || 'patch';
    let qs = '?mode=' + encodeURIComponent(m);
    if (targetW && targetH && targetW > 0 && targetH > 0) {
      qs += '&target_w=' + encodeURIComponent(Math.round(targetW))
        + '&target_h=' + encodeURIComponent(Math.round(targetH));
    }
    const resp = await fetch(absUrl('/api/export-raw/' + encodeURIComponent(sessionId) + qs));
    if (!resp.ok) {
      throw new Error('导出原始像素失败 (' + resp.status + ')，请确认后台已更新到最新版本');
    }
    const ab = await resp.arrayBuffer();
    if (ab.byteLength < 16) {
      throw new Error('原始像素响应头不完整');
    }
    const dv = new DataView(ab);
    const magic = String.fromCharCode(dv.getUint8(0), dv.getUint8(1), dv.getUint8(2), dv.getUint8(3));
    if (magic !== 'QRGB') {
      throw new Error('原始像素魔数不匹配: ' + magic);
    }
    const width = dv.getUint32(4, true);
    const height = dv.getUint32(8, true);
    const components = dv.getUint32(12, true);
    const rgba = new Uint8Array(ab, 16);
    if (rgba.length !== width * height * components) {
      throw new Error('原始像素长度校验失败: ' + rgba.length + ' != ' + (width * height * components));
    }
    return { width, height, components, rgba };
  }

  function proxyUrl(sessionId) {
    return absUrl('/api/proxy/' + encodeURIComponent(sessionId) + '?t=' + Date.now());
  }

  async function getUiSync() {
    return reqJson('/api/ui-sync', { method: 'GET', cache: 'no-store' });
  }

  async function saveUiSync(stateObj) {
    return reqJson('/api/ui-sync', {
      method: 'PUT',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(stateObj)
    });
  }

  global.LiteAPI = {
    getBaseUrl,
    setBaseUrl,
    sendLog,
    health,
    uploadImage,
    uploadRawPixels,
    enqueueTask,
    getQueue,
    cancelTask,
    retryTask,
    clearQueue,
    exportResultBuffer,
    exportRawPatch,
    proxyUrl,
    getUiSync,
    saveUiSync
  };
})(window);
