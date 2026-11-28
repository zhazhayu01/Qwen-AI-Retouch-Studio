/* SAM 3.1 Semantic Selection API Client (Zero-Temp-File Binary Prepare/Compose + Term Query) */
(function (global) {
  function getBaseUrl() {
    if (global.LiteAPI && typeof global.LiteAPI.getBaseUrl === 'function') {
      return global.LiteAPI.getBaseUrl();
    }
    return 'http://127.0.0.1:3000';
  }

  function isRemoteGateway() {
    const url = getBaseUrl().toLowerCase();
    return !(
      url.includes('127.0.0.1') ||
      url.includes('localhost') ||
      url.includes('192.168.') ||
      url.includes('10.') ||
      url.includes('172.16.')
    );
  }

  async function segStatus() {
    const resp = await fetch(getBaseUrl() + '/api/seg/status');
    const data = await resp.json();
    if (!resp.ok) throw new Error(data.error || ('获取分割状态失败 (' + resp.status + ')'));
    return data;
  }

  async function segPrepare(capture, options) {
    const opts = options || {};
    const headers = {
      'Content-Type': 'application/octet-stream',
      'X-Doc-Id': String(capture.docId || 'default'),
      'X-Pixel-Epoch': String(capture.pixelEpoch || '0'),
      'X-Pixel-Format': String(capture.pixelFormat || 'rgb8')
    };
    if (capture.width > 0) headers['X-Width'] = String(capture.width);
    if (capture.height > 0) headers['X-Height'] = String(capture.height);
    if (capture.origW > 0) headers['X-Orig-Width'] = String(capture.origW);
    if (capture.origH > 0) headers['X-Orig-Height'] = String(capture.origH);
    if (opts.force) headers['X-Force-Refresh'] = '1';

    const resp = await fetch(getBaseUrl() + '/api/seg/prepare', {
      method: 'POST',
      headers,
      body: capture.bytes
    });
    const text = await resp.text();
    let data = {};
    try { data = text ? JSON.parse(text) : {}; } catch (_) { data = { error: text }; }
    if (!resp.ok) throw new Error(data.error || ('同步画布失败 (' + resp.status + ')'));
    return data;
  }

  async function segQuery(docId, terms, options) {
    const opts = options || {};
    const resp = await fetch(getBaseUrl() + '/api/seg/query', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        doc_id: docId,
        terms,
        use_vitmatte: Boolean(opts.useVitmatte),
        force: Boolean(opts.force)
      })
    });
    const text = await resp.text();
    let data = {};
    try { data = text ? JSON.parse(text) : {}; } catch (_) { data = { error: text }; }
    if (!resp.ok) throw new Error(data.error || ('SAM3 语义识别失败 (' + resp.status + ')'));
    return data;
  }

  async function segCompose(params) {
    const resp = await fetch(getBaseUrl() + '/api/seg/compose', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(params)
    });
    if (!resp.ok) {
      let msg = '组合蒙版失败 (' + resp.status + ')';
      try {
        const err = await resp.json();
        if (err && err.error) msg = err.error;
      } catch (_) {}
      throw new Error(msg);
    }
    const buf = await resp.arrayBuffer();
    if (buf.byteLength < 12) {
      throw new Error('后端返回的二进制帧长度无效');
    }
    const view = new DataView(buf);
    const width = view.getUint32(0, true);
    const height = view.getUint32(4, true);
    const flags = view.getUint32(8, true);
    // CRITICAL: Always slice into a fresh zero-byteOffset ArrayBuffer!
    // Passing a subarray view (byteOffset=12) into PS UXP createImageDataFromBuffer causes native crashes.
    const payload = new Uint8Array(buf.slice(12));
    const elapsedMs = Number(resp.headers.get('x-seg-elapsed-ms') || '0');
    return { width, height, flags, payload, elapsedMs };
  }

  async function segPoints(docId, positive, negative, options) {
    const opts = options || {};
    const resp = await fetch(getBaseUrl() + '/api/seg/points', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        doc_id: docId,
        channel: opts.channel || '点选物体',
        positive: positive || [],
        negative: negative || [],
        use_vitmatte: Boolean(opts.useVitmatte)
      })
    });
    const text = await resp.text();
    let data = {};
    try { data = text ? JSON.parse(text) : {}; } catch (_) { data = { error: text }; }
    if (!resp.ok) throw new Error(data.error || ('SAM3 点选分割失败 (' + resp.status + ')'));
    return data;
  }

  async function segBbox(docId, channel, box, options) {
    const opts = options || {};
    const resp = await fetch(getBaseUrl() + '/api/seg/bbox', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        doc_id: docId,
        channel: channel || '框选物体',
        x: box.x,
        y: box.y,
        width: box.width,
        height: box.height,
        use_vitmatte: Boolean(opts.useVitmatte)
      })
    });
    const text = await resp.text();
    let data = {};
    try { data = text ? JSON.parse(text) : {}; } catch (_) { data = { error: text }; }
    if (!resp.ok) throw new Error(data.error || ('SAM3 框选吸附失败 (' + resp.status + ')'));
    return data;
  }

  async function segBasePreviewUrl(docId, maxSide) {
    const qs = maxSide ? ('?max_side=' + encodeURIComponent(String(maxSide))) : '';
    const resp = await fetch(getBaseUrl() + '/api/seg/preview/' + encodeURIComponent(docId) + qs);
    if (!resp.ok) return null;
    const buf = await resp.arrayBuffer();
    const b64 = global.PSLiteBridge.arrayBufferToBase64(buf);
    return 'data:image/jpeg;base64,' + b64;
  }

  global.SegClient = {
    isRemoteGateway,
    segStatus,
    segPrepare,
    segQuery,
    segPoints,
    segBbox,
    segBasePreviewUrl,
    segCompose
  };
})(window);
