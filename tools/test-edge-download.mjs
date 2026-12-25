import assert from 'node:assert/strict';
import {createHash, webcrypto as crypto} from 'node:crypto';
import {readFileSync} from 'node:fs';
import vm from 'node:vm';

const size = 16 * 1024 * 1024;
const pieces = [new Uint8Array(size).fill(17), Uint8Array.of(2, 3, 5, 7)];
const key = await crypto.subtle.generateKey({name:'AES-GCM', length:256}, true, ['encrypt','decrypt']);
const hash = createHash('sha256').update(pieces[0]).update(pieces[1]).digest('hex').toUpperCase();
const manifest = {schema:1, sha256:hash, cache:'A'.repeat(64), generation:'B'.repeat(64),
  key:Buffer.from(await crypto.subtle.exportKey('raw',key)).toString('hex'),
  size:size+4, partSize:size, versionCode:800041};
const tickets = new Set(['fresh','second','damaged']);
const edge = new Map();
let reads = 0, limited = false;
async function fetch(url) {
  if (url instanceof URL) {
    assert.equal(url.search,'?ggfm-manifest=1');
    if (!tickets.delete(url.pathname.split('/').pop())) return new Response(null,{status:404});
    return Response.json(manifest);
  }
  if (limited) return new Response('wait',{status:429,headers:{'Retry-After':'173'}});
  if (!edge.has(url)) {
    const i = Number(url.split('.').pop()), iv = new Uint8Array(12);
    new DataView(iv.buffer).setUint32(8,i);
    edge.set(url,new Uint8Array(await crypto.subtle.encrypt({name:'AES-GCM',iv},key,pieces[i])));
    reads++;
  }
  return new Response(edge.get(url));
}
const handlers = {};
const messages=[];
const clients={matchAll:async()=>[{postMessage:m=>messages.push(m)}]};
const env = vm.createContext({self:{clients,location:{origin:'https://example.com'},addEventListener(name,fn){handlers[name]=fn;}}, crypto, fetch, URL, Response, Uint8Array,
  DataView, ReadableStream, AbortController, setTimeout, clearTimeout});
vm.runInContext(readFileSync(new URL('../web/sha256.js',import.meta.url),'utf8'),env);
vm.runInContext(readFileSync(new URL('../web/download-sw.js',import.meta.url),'utf8'),env);
function redeem(t,query='?ggfm-apk=2'){
  let stream;
  handlers.fetch({request:{url:'https://example.com/api/v1/download/'+t+query,method:'GET',
    signal:new AbortController().signal},respondWith(response){stream=response;}});
  return stream;
}
assert.equal(redeem('fresh',''),undefined);
assert.equal(redeem('fresh','?direct=1'),undefined);
assert.equal(redeem('fresh','?ggfm-apk=1'),undefined);
assert.equal(redeem('fresh','?ggfm-manifest=1'),undefined);
for (const t of ['fresh','second']) {
  const response = await redeem(t);
  assert.match(response.headers.get('content-disposition'),/800041\.apk/);
  assert.equal(response.headers.get('content-type'),'application/vnd.android.package-archive');
  assert.deepEqual(Buffer.from(await response.arrayBuffer()), Buffer.concat(pieces));
  assert.equal(reads,2);
}
assert.equal((await redeem('fresh')).status,404);
for (const suffix of ['-armeabi-v7a','-arm64-v8a','-discord','-discord-armeabi-v7a','-discord-arm64-v8a']) {
  manifest.suffix=suffix;
  tickets.add('variant');
  const response=await redeem('variant');
  assert.ok(response.headers.get('content-disposition').endsWith('800041'+suffix+'.apk'));
  await response.arrayBuffer();
}
delete manifest.suffix;
// Authenticated, intact parts belonging to an unexpected completed APK.
tickets.add('wrong');
manifest.sha256='0'.repeat(64);
const check='f'.repeat(24);
const stream=(await redeem('wrong','?ggfm-apk=2&check='+check)).body.getReader();
assert.equal((await stream.read()).value.length,size);
await assert.rejects(stream.read(),/checksum mismatch/);
assert.ok(messages.some(m=>m.type==='ggfm-progress'));
assert.equal(messages.at(-1).type,'ggfm-integrity-failed');
assert.equal(messages.at(-1).check,check);
tickets.add('limited');
limited=true;
await assert.rejects((await redeem('limited','?ggfm-apk=2&check='+check)).arrayBuffer(),/HTTP 429/);
assert.equal(messages.at(-1).type,'ggfm-interrupted');
assert.equal(messages.at(-1).retry,173);
limited=false;
tickets.add('missing');
delete manifest.sha256;
await assert.rejects(redeem('missing'),/Invalid download manifest/);
manifest.sha256=hash;
manifest.generation = 'C'.repeat(64);
manifest.versionCode++;
assert.match((await redeem('damaged')).headers.get('content-disposition'),/800042\.apk/);
tickets.add('tampered');
edge.set('/?ggfm-part='+manifest.cache+'.'+manifest.generation+'.1',new Uint8Array(20));
await assert.rejects(async()=> (await redeem('tampered')).arrayBuffer());
console.log('Verified round trip, warm cache, redeemed ticket replay, version naming and tamper rejection');
