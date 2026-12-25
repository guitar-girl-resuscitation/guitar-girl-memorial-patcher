/* Browser service worker; runs on the player's device. */
self.addEventListener('install', event => event.waitUntil(self.skipWaiting()));
self.addEventListener('activate', event => event.waitUntil(self.clients.claim()));
self.addEventListener('fetch', event => {
  const url = new URL(event.request.url);
  if (event.request.method === 'GET' && url.origin === self.location.origin &&
      /^\/api\/v1\/download\/[A-Za-z0-9._-]+$/.test(url.pathname) && /^\?ggfm-apk=2(?:&check=[0-9a-f]{24})?$/.test(url.search)) {
    event.respondWith(download(url, event.request.signal));
  }
});

async function notify(check, data) {
  if (!check) return;
  try {
    const pages = await self.clients.matchAll({type:'window',includeUncontrolled:true});
    for (const page of pages) page.postMessage({...data,check});
  } catch {} // Closing the tab must not interrupt the download.
}

// Limit idle time, not total transfer time on slower connections.
async function readPart(path, signal, expected, report) {
  for (let attempt = 0; ; attempt++) {
    const request = new AbortController();
    const cancel = () => request.abort();
    signal.addEventListener('abort', cancel, {once:true});
    let timer;
    const reset = () => { clearTimeout(timer); timer=setTimeout(cancel,25000); };
    try {
      if (signal.aborted) throw Error('Cancelled');
      reset();
      const response = await fetch(path, {signal:request.signal, credentials:'omit', redirect:'error'});
      if (!response.ok) {
        await response.body?.cancel();
        const error = new Error('Part HTTP '+response.status);
        error.status=response.status;
        error.retry=Number(response.headers.get('retry-after')) || 0;
        throw error;
      }
      const reader = response.body.getReader();
      const bytes = new Uint8Array(expected);
      let count=0;
      for (;;) {
        const {value,done} = await reader.read();
        if (done) break;
        if (!value.length) continue;
        reset();
        bytes.set(value,count);
        count+=value.length;
        report(count);
      }
      if (count!==expected) throw Error('Truncated part');
      return bytes;
    } catch (error) {
      if (signal.aborted || attempt>=1 || error.status<500 || error.retry>2) throw error;
    } finally {
      clearTimeout(timer);
      signal.removeEventListener('abort',cancel);
      cancel();
    }
    await new Promise(resolve=>setTimeout(resolve,2000));
  }
}

async function download(url, signal) {
  const check = url.searchParams.get('check');
  url.search = 'ggfm-manifest=1';
  const response = await fetch(url, {cache:'no-store', redirect:'error', signal});
  // Also supports a draining generation which serves the original file here.
  if (!response.ok && check) {
    await notify(check,{type:'ggfm-interrupted',status:response.status,
      retry:Number(response.headers.get('retry-after'))||0});
    // Leave the page and its retry controls visible.
    return new Response(null,{status:204});
  }
  if (!response.ok || !response.headers.get('content-type')?.includes('application/json')) return response;
  const m = await response.json();
  if (m.schema !== 1 || !/^[0-9A-F]{64}$/.test(m.sha256) || !/^[0-9A-F]{64}$/.test(m.cache) ||
      !/^[0-9A-F]{64}$/.test(m.generation) || !/^[0-9a-f]{64}$/.test(m.key) ||
      !Number.isSafeInteger(m.size) || m.size <= 0 || !Number.isSafeInteger(m.versionCode) ||
      m.versionCode <= 0 || m.partSize !== 16 * 1024 * 1024) throw Error('Invalid download manifest');
  const key = await crypto.subtle.importKey('raw', Uint8Array.from(m.key.match(/../g), b => parseInt(b,16)),
      'AES-GCM', false, ['decrypt']);
  const abort = new AbortController();
  // Attachment handoff can end the navigation. Only stream cancellation
  // should stop subsequent part fetches.
  let lastNotice=0;
  function report(bytes) {
    const now=Date.now();
    if (now-lastNotice < 1000) return;
    lastNotice=now;
    void notify(check,{type:'ggfm-progress',bytes:Math.min(bytes,m.size),size:m.size});
  }
  const hash = new SHA256();
  let index = 0;
  const body = new ReadableStream({
    async pull(controller) {
      const path = '/?ggfm-part=' + m.cache + '.' + m.generation + '.' + index;
      const iv = new Uint8Array(12);
      new DataView(iv.buffer).setUint32(8, index, false);
      const size = Math.min(m.partSize, m.size - index * m.partSize);
      try {
        const bytes = await readPart(path, abort.signal, size+16, n=>report(index*m.partSize+Math.min(size,n)));
        if (bytes.byteLength !== size + 16) throw Error('Incomplete encrypted part');
        const plain = new Uint8Array(await crypto.subtle.decrypt({name:'AES-GCM', iv}, key, bytes));
        hash.update(plain);
        const last = ++index * m.partSize >= m.size;
        // Do not let the browser receive Content-Length bytes before verification.
        if (last && hash.hex() !== m.sha256) throw Error('APK checksum mismatch');
        controller.enqueue(plain);
        if (last) {
          controller.close();
          void notify(check,{type:'ggfm-verified'});
        }
      } catch (error) {
        if (check && !abort.signal.aborted) {
          await notify(check,{type:error.message==='APK checksum mismatch' || error.name==='OperationError'
            ? 'ggfm-integrity-failed' : 'ggfm-interrupted',status:error.status||0,retry:error.retry||0});
        }
        throw error;
      }
    },
    cancel() { abort.abort(); }
  });
  return new Response(body, {headers:{
    'Content-Type':'application/vnd.android.package-archive', 'Content-Length':String(m.size),
    'Content-Disposition':'attachment; filename=Guitar-Girl-Fan-Memorial-Build-' + m.versionCode + (['-armeabi-v7a','-arm64-v8a','-discord','-discord-armeabi-v7a','-discord-arm64-v8a'].includes(m.suffix) ? m.suffix : '') + '.apk',
    'Cache-Control':'private, no-store'
  }});
}
