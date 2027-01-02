import { readFileSync } from 'node:fs';
import vm from 'node:vm';
import assert from 'node:assert/strict';
const html=readFileSync(new URL('../web/index.html',import.meta.url),'utf8');
assert.doesNotMatch(html,/universalinstaller|XAPK installer|安装器|安裝程式/i);
assert.equal((html.match(/"download": "[^"]*(?<!X)APK/g)||[]).length,5);
// XAPK can be ZIP, octet-stream, or unknown to Android's document provider.
// An accept filter can hide valid files before our content hash check runs.
const fileInput=html.match(/<input\b[^>]*\bid="source"[^>]*>/)[0];
assert.match(fileInput,/\btype="file"/);
assert.doesNotMatch(fileInput,/\baccept\s*=/i);
assert.match(html,/const ok=digest===health\.sourceSha256\.toUpperCase\(\)/);
assert.match(html,/if\(busy\|\|!file\|\|!health\|\|digest!==health\.sourceSha256\.toUpperCase\(\)\)return/);
const script=html.match(/<script>([\s\S]*?)<\/script>/)[1];
function element(){return {textContent:'',value:'',disabled:false,children:[],dataset:{},setAttribute(k,v){this[k]=v},append(...children){this.children.push(...children)},replaceChildren(...children){this.children=children}}}
async function page(browserLanguage, stored, blocked=false, prebuilt=true, discord=false, search=""){
 const nodes=new Map();
 for(const id of ['source','status','patchLog','logLines','cacheHit','progress','language','filename','upload','hash','versions','abi','mode','rpcOption','rpc','rpcSize','hint','rev','drop','artifact','awaitBuild','apkDigest','certificate'])nodes.set(id,element());
 nodes.get('upload').disabled=true;
 nodes.set('rpcReminder',{...element(),hidden:true});
 nodes.get('rpcOption').hidden=true;
 for(const id of ['rules','rulesContinue','rulesRetry','rulesBar','rulesDialog'])nodes.set(id,{...element(),hidden:id!=='rules'});
 const dialog=nodes.get('rulesDialog');
 Object.assign(dialog,{open:false,addEventListener(k,fn){this[k]=fn},showModal(){this.open=true},close(){this.open=false}});
 nodes.get('language').parentNode=element();
 for(const id of ['rulesRetry','helpRetry','workRetry'])nodes.set(id,{...element(),scrollIntoView(){}});
 nodes.get('rules').elements={sharing:{value:''},help:{value:''},work:{value:''}};
 for(const id of ['sharingStep','helpStep','workStep'])nodes.set(id,{...element(),querySelector:()=>({focus(){}})});
 nodes.get('source').focus=()=>{};
 const labels=[...html.matchAll(/data-i18n="([^"]+)"/g)].map(m=>Object.assign(element(),{dataset:{i18n:m[1]}}));
 const document={documentElement:{},getElementById:id=>nodes.get(id),querySelectorAll:q=>q==='[data-i18n]'?labels:[],createElement:element,createTextNode:text=>({textContent:text})};
 const storage={value:stored,getItem(k){if(k==='ggfm.sharing.v1'&&!blocked)return this.passed;if(blocked)throw Error('blocked');return this.value},setItem(k,v){if(blocked)throw Error('blocked');if(k==='ggfm.sharing.v1')this.passed=v;else this.value=v}};
 const context=vm.createContext({document,performance,URLSearchParams,location:{search},navigator:{language:browserLanguage},localStorage:storage,
  fetch:async()=>({ok:true,json:async()=>({discordAvailable:discord,prebuiltEnabled:prebuilt,sourceVersion:'8.0.0',sourceSha256:'ABCD'})}),requestAnimationFrame:cb=>cb()});
 vm.runInContext(script,context);
 await vm.runInContext('ready',context);
 assert.equal(vm.runInContext('Object.values(messages).every(dict=>Object.keys(dict).sort().join()===Object.keys(messages.en).sort().join() && Object.keys(dict).every(key=>(dict[key].match(/{\\w+}/g)||[]).sort().join()===(messages.en[key].match(/{\\w+}/g)||[]).sort().join()))',context),true);
 assert.equal(dialog.open,true);
 let cancelled=false;
 dialog.cancel({preventDefault(){cancelled=true}});
 assert.ok(cancelled);
 const rules=nodes.get('rules');
 const answer=(value,group='sharing')=>{rules.elements[group].value=value;rules.onchange();rules.onsubmit({preventDefault(){}})};
 for(const wrong of ['cloud','dm']){
   answer(wrong);
   assert.equal(nodes.get('rulesRetry').hidden,false);
   assert.equal(dialog.open,true);
   assert.equal(storage.passed,undefined);
 }
 answer('link');
 for(const [group,wrong,right] of [['help','direct','guide'],['work','paid','free']]){
   answer(wrong,group);
   assert.equal(nodes.get(group+'Retry').hidden,false);
   assert.equal(dialog.open,true);
   assert.equal(storage.passed,undefined);
   answer(right,group);
 }
 assert.equal(dialog.open,false);
 assert.equal(storage.passed,blocked?undefined:'passed');
 return {context,nodes,document,storage,labels};
}
const en=await page('en-US',null);
assert.match(html,/<button[^>]+id="guide"[^>]+aria-controls="installTour"/);
assert.doesNotMatch(html,/<section class="guide"|data-i18n="step[123]"/);
const walkthrough=html.split('<dialog id="installTour"')[1].split('</dialog>')[0];
assert.doesNotMatch(walkthrough,/<(?:a |input|form|video|iframe|img)\b/i);
assert.equal((walkthrough.match(/data-i18n="tourTab/g)||[]).length,5);
for(const copy of vm.runInContext('Object.values(messages)', en.context)){
 for(let i=1;i<=5;i++)for(const field of ['tourTab','tourTitle','tourBody'])assert.ok(copy[field+i]);
 assert.match(copy.tourBody1,/8\.0\.0/);
 assert.match(copy.tourWarning,/XAPK/);
 assert.match(copy.rulesRisk,/NEOWIZ/);
 assert.doesNotMatch(copy.tourBody2,/ZArchiver|安装|安裝|install|インストール|설치/i);
 assert.match(copy.tourBody2,/\.xapk/i);
 assert.match(copy.tourBody5,/\.apk/i);
 assert.match(copy.packageHint,/APKPure.*Softonic.*8\.0\.0/);
 assert.match(copy.mismatch,/8\.0\.0.*XAPK/);
 for(const key of ['matchedCache','matchedUpload'])assert.match(copy[key],/XAPK/);
 assert.match(copy.installHint,/XAPK.* APK/);
 assert.match(copy.shareReason,/XAPK.* APK/);
 for(const key of ['helpGuide','shareTitle','sharebody'])assert.match(copy[key],/Discord/);
 assert.match(copy.originalOnly,/8\.0\.0 XAPK.*APK/);
 assert.ok(copy.tourBody3.includes(copy.build));
 assert.ok(copy.tourBody4.includes(copy.download));
 assert.ok(copy.tourBody5.includes(copy.tourStart));
}

const rpcPage=await page('en-US',null,false,true,true);
assert.equal(rpcPage.nodes.get('rpcOption').hidden,false);
assert.equal(rpcPage.nodes.get('rpc').checked,false);
assert.equal(rpcPage.nodes.get('rpcReminder').hidden,true);
assert.match(html,/<input id="rpc"[^>]+autocomplete="off"/);
assert.ok(vm.runInContext('Object.values(messages).every(m=>m.rpcHint.includes("13") && m.rpcHint.includes("Discord") && m.networkOptions.includes("IP"))',rpcPage.context));
assert.ok(html.indexOf('id="serviceTerms"') < html.indexOf('id="upload"'));
assert.match(html,/id="serviceTerms"[\s\S]*?\/TERMS\.md"[\s\S]*?\/PRIVACY\.md"/);
const unavailable=await page('en',null,false,true,false,'?discord=1');
assert.equal(unavailable.nodes.get('rpcOption').hidden,true);
for(const cached of [true,false]){
 const {context,nodes}=await page('zh-CN',null,false,cached,true,'?discord=1');
 const rpc=nodes.get('rpc');
 assert.equal(rpc.checked,false);
 assert.equal(nodes.get('rpcReminder').hidden,false);
 assert.match(rpc['aria-describedby'],/rpcReminder/);
 async function checkVariant(wantRpc){
  let requested;
  context.fetch=async url=>{
   requested=url;
   return {ok:true,json:async()=>({discord:wantRpc,downloadToken:'transfer'})};
  };
  await vm.runInContext('prepareDownload({downloadToken:"test",transferSupported:true})',context);
  assert.equal(requested,'/api/v1/download/test'+(wantRpc?'?abi=standard&discord=1':''));
 }
 await checkVariant(false);
 rpc.checked=true; // A restored form value is not a user action.
 await checkVariant(false);
 rpc.onchange({isTrusted:false});
 assert.equal(rpc.checked,false);
 rpc.checked=true;
 rpc.onchange({isTrusted:true});
 assert.equal(vm.runInContext('completed',context),null);
 nodes.get('language').value='ja';
 nodes.get('language').onchange();
 await checkVariant(true);
 rpc.checked=false;
 rpc.onchange({isTrusted:true});
 assert.equal(vm.runInContext('completed',context),null);
 await checkVariant(false);
}
assert.equal(vm.runInContext("!!health.discordAvailable",en.context),false);
rpcPage.nodes.get('rpc').checked=true;
rpcPage.nodes.get('rpc').onchange({isTrusted:true});
rpcPage.nodes.get('abi').value='arm64-v8a';
rpcPage.context.fetch=async url=>{
 assert.equal(url,'/api/v1/download/start?abi=arm64-v8a&discord=1');
 return {ok:true,json:async()=>({abi:'arm64-v8a',discord:false})};
};
await assert.rejects(vm.runInContext('prepareDownload({downloadToken:"start",transferSupported:true})',rpcPage.context),/build changed/);
assert.equal(en.document.documentElement.lang,'en');
assert.equal(en.nodes.get('upload').textContent,'Build memorial edition');
assert.equal(en.nodes.get('versions').children.length,3);
assert.equal(en.nodes.get('versions').children[0].children[1].textContent,'Not recorded');
vm.runInContext("health.components={server:{commit:'97d8c39dee247f30e9576612eff88022ba063c40',sourceUpdatedAt:'2026-09-06T09:26:51Z'}};renderVersions()",en.context);
assert.equal(en.nodes.get('versions').children[0].children[1].textContent,'97d8c39');
assert.equal(en.nodes.get('versions').children[0].children[2].textContent,'2026-09-06 09:26:51 UTC');
assert.match(en.nodes.get('status').textContent,/original Guitar Girl 8\.0\.0 XAPK/);
assert.ok(html.indexOf('data-i18n="platform"') < html.indexOf('id="source"'));
assert.ok(vm.runInContext('Object.values(messages).every(m=>m.platform.includes("Android 7.0+") && m.platform.includes("OpenGL ES 3.0+"))',en.context));
en.nodes.get('abi').value='armeabi-v7a';
en.nodes.get('abi').onchange();
assert.match(en.nodes.get('mode').textContent,/ARMv7/);
en.nodes.get('abi').value='standard';
en.nodes.get('abi').onchange();
assert.ok(en.labels.every(label=>label.textContent && label.textContent!==label.dataset.i18n));
let exchanges=0;
en.context.fetch=async(url,options)=>{
 assert.equal(url,'/api/v1/download/one-use-token');
 assert.equal(options.method,'POST');
 exchanges++;
 return {ok:true,json:async()=>({downloadToken:'transfer-link',apkSha256:'A'.repeat(64),signerSha256:'B'.repeat(64)})};
};
await vm.runInContext('prepareDownload({downloadToken:"one-use-token",transferSupported:true})',en.context);
assert.equal(en.nodes.get('status').className,'complete');
assert.equal(en.nodes.get('apkDigest').textContent,'A'.repeat(64));
assert.equal(en.nodes.get('certificate').textContent,'B'.repeat(64));
assert.equal(en.nodes.get('status').children.length,3);
assert.equal(en.nodes.get('status').children[2]['aria-describedby'],'shareReminder');
assert.match(en.nodes.get('status').children[1].children[0].textContent,/Share this page/);
const url=en.nodes.get('status').children[2].href;
assert.equal(url,'/api/v1/download/transfer-link?ggfm-apk=2');
en.nodes.get('language').value='zh';en.nodes.get('language').onchange();
assert.equal(en.storage.value,'zh');
assert.equal(en.document.documentElement.lang,'zh-Hans');
assert.equal(en.nodes.get('status').children[2].href,url);
assert.match(en.nodes.get('status').children[1].children[0].textContent,/分享项目页面/);
assert.equal(exchanges,1);
assert.match(en.nodes.get('status').children[2].textContent,/下载/);
assert.match(html,/#status\.complete\{[^}]*flex-direction:column[^}]*gap:14px/);
assert.match(html,/button,a\.button\{display:inline-flex/);
vm.runInContext("show('hashing')",en.context);
assert.equal(en.nodes.get('status').className,'');
assert.equal(en.nodes.get('upload').disabled,true);
const zh=await page('zh-TW',null,true,false);
assert.equal(zh.document.documentElement.lang,'zh-Hant');
assert.equal(zh.nodes.get('upload').textContent,'製作紀念版');
zh.nodes.get('source').files=[{name:'too-large.xapk',size:769*1024*1024}];
await zh.nodes.get('source').onchange();
assert.match(zh.nodes.get('status').textContent,/768 MiB/);
assert.equal(zh.nodes.get('upload').disabled,true);
assert.equal((await page('es-ES',null)).document.documentElement.lang,'en');
assert.equal((await page('zh-CN','en')).document.documentElement.lang,'en');
assert.equal((await page('en','invalid')).document.documentElement.lang,'en');
console.log('browser i18n: language detection, storage fallback, key parity, modes, errors and download preservation OK');

for (const [tag,expected] of [['zh-HK','zh-Hant'],['zh-MO','zh-Hant'],['zh-Hans-TW','zh-Hans'],['zh-Hant-CN','zh-Hant'],['zh-SG','zh-Hans'],['ja-JP','ja'],['ko-KR','ko']]) {
 const view=await page(tag,null);
 assert.equal(view.document.documentElement.lang,expected);
 assert.ok(view.labels.every(label=>label.textContent && label.textContent!==label.dataset.i18n));
}
assert.equal(vm.runInContext("preferredLanguage(['fr-CA','ko-KR','en'])",en.context),'ko');
assert.equal((await page('ja-JP','zh-Hant')).document.documentElement.lang,'zh-Hant');

for (const abi of ['armeabi-v7a','arm64-v8a']) {
  en.nodes.get('abi').value=abi;
  en.nodes.get('abi').onchange();
  assert.equal(en.nodes.get('artifact').hidden,true);
  assert.equal(en.nodes.get('hint').className,'warn');
  en.context.fetch=async url=>{
    assert.equal(url,'/api/v1/download/t?abi='+abi);
    return {ok:true,json:async()=>({downloadToken:'selected',abi})};
  };
  await vm.runInContext('prepareDownload({downloadToken:"t",transferSupported:true})',en.context);
  assert.ok(en.nodes.get('status').children[2].textContent.includes(abi));
  await assert.rejects(vm.runInContext('prepareDownload({downloadToken:"legacy"})',en.context));
}

for(const cached of [true,false]){
  const {context,nodes}=await page('en',null,false,cached);
  const log=nodes.get('logLines'), badge=nodes.get('cacheHit');
  assert.equal(nodes.get('patchLog').hidden,true);
  vm.runInContext("file={size:4096}; digest='ABCD'; status.querySelector=()=>({focus(){}})",context);
  context.fetch=async url=>{
    assert.equal(nodes.get('status').hidden,true);
    assert.equal(badge.hidden,true);
    assert.equal(url,cached?'/api/v1/prebuilt/challenge':'/api/v1/patch');
    throw Error('offline');
  };
  await nodes.get('upload').onclick();
  const failedRow=log.children.at(-1);
  assert.equal((cached?failedRow:failedRow.children[0]).className,'logLine fail');
  assert.equal(nodes.get('status').hidden,false);
  assert.equal(badge.hidden,true);
  context.fetch=async url=>({ok:true,json:async()=>url.endsWith('challenge')?
    {sourceSize:4096,offsets:[0],chunkSize:4096}:{downloadToken:'test'}});
  context.btoa=btoa;
  context.sample=new Blob([new Uint8Array(4096)]);
  vm.runInContext('file=sample',context);
  await nodes.get('upload').onclick();
  assert.equal(log.children.length,3);
  assert.ok(log.children.every(row=>(row.className==='buildDetails'?row.children[0]:row).className==='logLine ok'));
  assert.equal(badge.hidden,!cached);
  nodes.get('language').value='zh';nodes.get('language').onchange();
  assert.equal(log.children[2].children[1].textContent,'下载链接已就绪');
  nodes.get('abi').onchange();
  assert.equal(nodes.get('patchLog').hidden,true);
}
console.log('build log: cache, upload, error, retry, language and reset OK');

const full=await page('en',null,false,false);
const ctx=full.context;
Object.assign(ctx,{ReadableStream,TextDecoder});
vm.runInContext("file={size:4096}; digest='ABCD'; status.querySelector=()=>({focus(){}})",ctx);
for(const terminal of ['ready','failed','truncated']){
  let send;
  ctx.fetch=async(url,options)=>{
    assert.equal(options.headers.Accept,'application/x-ndjson');
    return new Response(new ReadableStream({start(c){send=c}}),{headers:{'Content-Type':'application/x-ndjson'}});
  };
  const work=full.nodes.get('upload').onclick();
  const enc=new TextEncoder();
  send.enqueue(enc.encode('{"stage":"extr'));
  send.enqueue(enc.encode('act","ms":12}\n{"stage":"merge","ms":35}\n'));
  await new Promise(resolve=>setImmediate(resolve));
  const detail=full.nodes.get('logLines').children[1];
  detail.open=true;
  const trace=detail.children[1];
  assert.equal(trace.children.length,3);
  assert.equal(trace.children[2].className,'logLine wait');
  if(terminal==='ready')send.enqueue(enc.encode('{"ready":{"downloadToken":"demo"},"ms":93}\n'));
  if(terminal==='failed')send.enqueue(enc.encode('{"failed":true,"status":500}\n'));
  send.close();
  await work;
  assert.equal(full.nodes.get('logLines').children[1].open,true);
  assert.equal(trace.children[2].className,terminal==='ready'?'logLine ok':'logLine fail');
  assert.equal(full.nodes.get('status').className,terminal==='ready'?'complete':'error');
}
console.log('build stream: split packets, live updates, retained expansion, failure and truncation OK');
