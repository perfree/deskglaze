(function (n, info, extend) {
'use strict';
const { parse, stringify } = JSON, S = String;
const i = parse(info), on = new Map(), timers = new Map(), calls = new Map();
let seq = 0;
const data = Object.create(null);
try { Object.assign(data, parse(n.saved)); } catch {}
const has = k => Object.prototype.hasOwnProperty.call(data, k);
const put = (k, v) => n.put(k, stringify(v === undefined ? null : v) ?? 'null');
const list = (k, v) => { if (!Array.isArray(v)) throw new TypeError('array expected'); put(k, v); };
const text = v => v == null ? '' : S(v);
const save = () => n.store(stringify(data));
const call = f => new Promise((ok, no) => { const id = ++seq; f(id); calls.set(id, { ok, no }); });
const B64 = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';
const b64enc = bytes => {
  let o = '';
  for (let i = 0; i < bytes.length; i += 3) {
    const a = bytes[i], b = i + 1 < bytes.length ? bytes[i + 1] : 0, c = i + 2 < bytes.length ? bytes[i + 2] : 0;
    const v = (a << 16) | (b << 8) | c;
    o += B64[(v >> 18) & 63] + B64[(v >> 12) & 63] + (i + 1 < bytes.length ? B64[(v >> 6) & 63] : '=') + (i + 2 < bytes.length ? B64[v & 63] : '=');
  }
  return o;
};
const b64dec = s => {
  const c = new Int8Array(128).fill(-1);
  for (let i = 0; i < 64; i++) c[B64.charCodeAt(i)] = i;
  const len = s.length, pad = s.endsWith('==') ? 2 : s.endsWith('=') ? 1 : 0;
  const out = new Uint8Array((len >> 2) * 3 - pad);
  let p = 0;
  for (let i = 0; i < len; i += 4) {
    const v = (c[s.charCodeAt(i)] << 18) | (c[s.charCodeAt(i + 1)] << 12) | ((Math.max(0, c[s.charCodeAt(i + 2)])) << 6) | Math.max(0, c[s.charCodeAt(i + 3)]);
    out[p++] = (v >> 16) & 255;
    if (p < out.length) out[p++] = (v >> 8) & 255;
    if (p < out.length) out[p++] = v & 255;
  }
  return out;
};
const toBytes = x => x instanceof Uint8Array ? x : ArrayBuffer.isView(x) ? new Uint8Array(x.buffer, x.byteOffset, x.byteLength) : new Uint8Array(x);
const extra = {dock:Object.create(null),commands:Object.create(null)};
const commands = new Map();
const publish = () => put(6, extra);
// Requests and bus replies are bound to an instance and expire independently.
const requests = new Map(), services = new Map(), pending = new Map();
function rpc(method,arg) {
  return new Promise((resolve,reject) => {
    if (requests.size>=32) throw Error("too many requests");
    const id=++seq;
    const timeout=setTimeout(()=>{ requests.delete(id); reject(Error("host timeout")); },5000);
    try {
      if (!n.request(stringify({seq:id,method,arg}))) throw Error("host queue or payload limit");
      requests.set(id,{resolve,reject,timeout});
    } catch(e) { clearTimeout(timeout); reject(e); }
  });
}
const sendBus = (kind,to,name,data,token,version)=>rpc("bus",{kind,to,name,data,token,version});
async function receiveBus(b) {
  if(b.kind==="event") {
    for(const fn of on.get("bus:"+b.name)??[]) try {fn(b.data,b.from);} catch(e){n.fail(e);}
  } else if(b.kind==="call") {
    const service=services.get(b.name);
    let result;
    try {
      if(!service || !service.allow.includes(b.from) || (b.version!=null&&b.version!==service.version)) throw Error("service unavailable");
      result={value:await service.fn(b.data,b.from)};
    } catch(e) {result={error:S(e)};}
    await sendBus("reply",b.from,b.name,result,b.token);
  } else if(b.kind==="reply") {
    const task=pending.get(b.token);
    if(!task || task.to!==b.from || task.name!==b.name) return;
    task.finish(b.data?.error,b.data?.value);
  }
}
function invoke(to,name,data,version) {
  return new Promise((ok,no)=>{
    if(pending.size>=16) throw Error("too many calls");
    const token=i.rev+"."+ ++seq;
    const finish=(err,value)=>{
      if (!pending.delete(token)) return;
      clearTimeout(t); if(err) no(Error(err)); else ok(value);
    };
    const t=setTimeout(()=>finish("service timeout"),5000);
    pending.set(token,{to,name,finish});
    sendBus("call",to,name,data,token,version).then(n=>{if(!n) finish("service offline");},e=>finish(S(e)));
  });
}

const native = (method,arg="")=>call(id=>n.native(id,method,S(arg))).then(r=>parse(r.body));
// Structured panels are compiled only for plugins using this API. Native arrays
// keep their original wire format, including custom Canvas and Columns.
let tree, overlay, actions, elements;
const pages=new Map();
function renderPanel() {
  actions=new Map(); elements=new Map();
  const action=fn=>{const k="@ui/"+actions.size;actions.set(k,fn);return k;};
  const visit=(node,depth=0)=>{
    if(depth>12) throw RangeError("UI depth");
    if(Array.isArray(node))return node.flatMap(x=>visit(x,depth+1));
    if(node==null)return [];
    if(typeof node!=="object")return [{tag:"text",text:S(node)}];
    if(node.id)elements.set(node.id,node);
    const type=node.type??node.tag;
    const kids=node.children??node.items??[];
    if(type==="column" || type==="scroll" || type==="flex" && node.direction!=="row") {
      const out=[];
      for(const child of kids) {
        if(node.gap && out.length)out.push({tag:"gap",size:node.gap});
        out.push(...visit(child,depth+1));
      }
      return out;
    }
    if(type==="grid" || type==="flex") {
      const rows=[],n=Math.min(8,Math.max(1,Math.floor(node.cols||kids.length||1)));
      for(let j=0;j<kids.length;j+=n) rows.push({tag:"columns",items:kids.slice(j,j+n).map(x=>visit(x,depth+1))});
      return rows;
    }
    if(type==="tabs") {
      const titles=kids.slice(0,8).map(v=>S(v.title??v));
      const index=Math.max(0,Math.min(node.index||0,titles.length-1));
      return [{tag:"select",options:titles,value:titles[index],act:action(e=>{
        node.index=Math.max(0,titles.indexOf(e.text)); renderPanel(); node.onChange?.(node.index);
      })},...visit(kids[index]?.children,depth+1)];
    }
    if(type==="list" || type==="virtualList") {
      const n=Math.max(1,Math.min(100,node.pageSize||30));
      const id=node.id||"default";
      const page=Math.max(0,Math.min(pages.get(id)||0,Math.ceil(kids.length/n)-1));
      const out=visit(kids.slice(page*n,page*n+n).map((v,j)=>node.render?node.render(v,page*n+j):v),depth+1);
      if(kids.length>n) {
        const button=(label,d)=>({tag:"button",text:label,act:action(()=>{pages.set(id,page+d);renderPanel();})});
        out.push({tag:"columns",items:[[button("‹",-1)],[{tag:"text",text:(page+1)+" / "+Math.ceil(kids.length/n)}],[button("›",1)]]});
      }
      return out;
    }
    if(type==="markdown")return S(node.text).split(/\r?\n/).slice(0,180).map(t=>({
      tag:/^#+ /.test(t)?"title":t?"text":"gap", text:t.replace(/^#+ /,"").replace(/^[-*] /,"• ").replaceAll("**",""),bold:/^\*\*/.test(t)
    }));
    const {type:_,id,children,onClick,...item}=node;
    item.tag=type||"text";
    if(onClick)item.act=action(onClick);
    return [item];
  };
  list(3,visit(overlay?.body??tree));
}
function panel(value) {
  if(overlay)overlay.finish(null);
  tree=value; pages.clear();
  if(Array.isArray(value)) {actions=elements=undefined; return list(3,value);}
  if(!value || typeof value!=="object")throw TypeError("panel");
  renderPanel();
}
function dialog(title,items) {
  if(overlay)overlay.finish(null);
  return new Promise(resolve=>{
    const finish=v=>{overlay=null;renderPanel();resolve(v);};
    const body=[{tag:"title",text:title},...items.map((v,i)=>({tag:"button",text:v.title??S(v),onClick:()=>finish(v.value??i)})),
      {tag:"button",text:i.cancel??(i.lang==="zh"||i.lang==="zh-TW"?"取消":"Cancel"),onClick:()=>finish(null)}];
    overlay={finish,body};renderPanel();
  });
}
const ui={
  update(id,patch) {
    const node=elements?.get(id);
    if(!node) return false;
    Object.assign(node,patch); renderPanel(); return true;
  },
  dialog,contextMenu:items=>dialog("",items),
  window(name,options) {
    let state={x:80,y:80,w:320,h:180,level:"top",hit:true,glass:14,...options}, drag;
    const draw=()=>desk.layer(name,{...state,draw:typeof state.draw==="function"?state.draw(state):state.draw});
    const off=desk.on("layer",e=>{
      if(e.name!==name)return;
      if(e.type==="down" && e.button===0) {
        const x=e.x-state.x,y=e.y-state.y;
        if(x>state.w-18 && y>state.h-18)drag={resize:true,x:e.x-state.w,y:e.y-state.h};
        else if(y<28)drag={x,y};
      }
      if(e.type==="up")drag=null;
      if(e.type==="move" && drag) {
        if(drag.resize){state.w=Math.max(120,e.x-drag.x);state.h=Math.max(80,e.y-drag.y);draw();}
        else {state.x=e.x-drag.x;state.y=e.y-drag.y;desk.layer(name,{x:state.x,y:state.y});}
      }
      state.onEvent?.(e);
    });
    draw();
    return {update(patch){Object.assign(state,patch);draw();},close(){off();desk.layer(name,null);}};
  }
};
const desk = {
  webview:{open:(name,w=720,h=480)=>n.web(S(name),w,h), close:()=>n.web("",0,0)},
  ui, permissions: Object.freeze([...(i.perms??[])]),
  system: {stats:()=>rpc("stats"),power:()=>native("power"),disk:(letter="C")=>native("disk",letter),
    desktop:()=>rpc("desktop"),screens:()=>native("screens"),network:()=>rpc("network")},
  devices:{microphoneMuted:v=>native("mic",v),radio:(device,on)=>native("radio",device+":"+(on?"on":"off"))},
  audio: {get:()=>rpc("audio"), set:opts=>rpc("audio",opts), output:id=>rpc("output",id)},
  media: {get:()=>rpc("media"), cover:()=>rpc("cover"), on:fn=>desk.on("media",fn), seek:f=>rpc("seek",f),
    playPause:()=>desk.open(":playpause"), next:()=>desk.open(":next"), previous:()=>desk.open(":prev")},
  clipboard: {readText:()=>native("clipRead"),writeText:v=>native("clipWrite",v)},
  windows: {list:()=>rpc("windows"),activate:id=>rpc("activate",id), minimize:id=>rpc("windowOp",{id,action:"minimize"}),
    maximize:id=>rpc("windowOp",{id,action:"maximize"}),restore:id=>rpc("windowOp",{id,action:"restore"}),move:(id,rect)=>rpc("windowOp",{...rect,id,action:"move"})},
  apps: {list:()=>rpc("apps"),launch:id=>rpc("launch",id)},
  files: {
    chooseFolder:()=>call(id=>n.directory(id,"choose","")).then(r=>parse(r.body)),
    releaseFolder:()=>call(id=>n.directory(id,"revoke","")).then(()=>{}),
    list:()=>call(id=>n.directory(id,"list","")).then(r=>parse(r.body)),
    readSelected:name=>call(id=>n.directory(id,"read",S(name))).then(r=>r.body),
    readText:name=>call(id=>n.file(id,S(name),null)).then(r=>r.body),
    writeText:(name,v)=>call(id=>n.file(id,S(name),S(v))).then(()=>{})},
  wallpaper: {color:()=>rpc("wallpaper"),set:file=>native("wallSet",file)},
  notification: {list:()=>rpc("notifications"),show:v=>desk.notify(v)},
  events: {emit:(name,data)=>sendBus("event","*",name,data), on:(name,fn)=>desk.on("bus:"+name,fn)},
  plugins: { call:invoke, expose(name,allow,fn,version=1) {
    if(!Array.isArray(allow) || typeof fn!=="function") throw TypeError("service requires caller ids and function");
    const entry={allow:[...allow],fn,version}; services.set(name,entry); return ()=>services.get(name)===entry&&services.delete(name);
  }},
  id: i.id, instance: i.id.split('~')[1] ?? '',
  commands: {
    register(id,opts,fn) {
      if (!/^[a-zA-Z0-9._-]{1,48}$/.test(id) || typeof fn!=='function' || commands.size>=32) throw new TypeError('command');
      commands.set(id,fn); extra.commands[id]=S(opts.title??id); publish();
      return () => {commands.delete(id); delete extra.commands[id]; publish();};
    }
  },
  lang: i.lang, dark: !!i.dark, api: i.api, settings: i.sets ?? {},
  bar: (...a) => put(0, a.at(-1)), sub: v => put(1, text(v)), menu: v => list(2, v), panel, island: (...a) => put(4, a.at(-1)), control: v => put(5, v),
  layer: (name, v) => {
    const m = v == null || typeof v !== 'object' ? '' : `${v.x ?? ''},${v.y ?? ''},${v.w ?? ''},${v.h ?? ''},${v.hit === undefined ? '' : (v.hit ? 1 : 0)},${v.screen === undefined ? '' : '@' + S(v.screen ?? '').replaceAll(',', '')}`;
    n.layer(S(name), stringify(v ?? null), m);
  },
  islandHost: {focus:id=>rpc("islandFocus",id), render: frame => {extra.frame=frame; publish();}, onChange: fn => desk.on("islandState",fn) },
  dock: { list:()=>rpc("dock"), item: (id,v) => { extra.dock[id]=v; publish(); }, poke: (id, v) => { const no = v == null || v.x == null && v.y == null; n.poke(Number(id), no ? NaN : Number(v.x) || 0, no ? NaN : Number(v.y) || 0, S(v?.screen ?? '')); } },
  peers: (id = '') => parse(n.peers(text(id))),
  send: (to, v) => n.send(S(to), stringify(v === undefined ? null : v) ?? 'null'),
  hints: (k, v) => n.hints(S(k), stringify(Array.isArray(v) ? v : []) ?? '[]'),
  notify: v => { if (typeof v !== 'object' || !v) v = { title: v }; n.notify(text(v.title), text(v.sub), text(v.icon)); },
  open: (t, a) => n.open(text(t), text(a)),
  set: (k, v) => n.set(S(k), v == null ? '' : typeof v === 'boolean' ? (v ? '1' : '0') : S(v)),
  on(name, fn) {
    if (typeof fn !== 'function') throw new TypeError('function expected');
    if (name === 'peers') n.wantPeers(true);
    if (!on.has(name)) on.set(name, []);
    on.get(name).push(fn);
    return () => {
      on.set(name, on.get(name).filter(f => f !== fn));
      if (name === 'peers' && !on.get(name).length) n.wantPeers(false);
    };
  },
  storage: {
    get: (k, d) => has(k) ? data[k] : d,
    set(k, v) { const had = has(k), old = data[k]; data[k] = v; try { save(); } catch (e) { if (had) data[k] = old; else delete data[k]; throw e; } },
    remove(k) { delete data[k]; save(); },
  },
  readText: f => n.read(S(f)),
  run: (cmd, o) => call(id => n.run(id, S(cmd), Number(o?.timeout ?? 10) || 10)).then(r => r.body),
  ipc: {
    copyData(o = {}) {
      const wantBytes = o.encoding === 'bytes';
      const hasRaw = o.data != null;
      let reqText = null, reqB64 = null;
      if (hasRaw) reqB64 = b64enc(toBytes(o.data));
      else reqText = o.text == null ? '' : S(o.text);
      const replyAt = o.replyAt == null ? -1 : Number(o.replyAt);
      const replyDw = o.replyDwData == null ? -1 : Number(o.replyDwData);
      const timeout = o.timeout == null ? 1500 : Number(o.timeout);
      const expectReply = o.expectReply !== false;
      return call(id => n.copyData(id, { class: S(o.class ?? ''), title: o.title == null ? null : S(o.title), dwData: Number(o.dwData ?? 0), text: reqText, b64: reqB64, replyAt: replyAt, replyDwData: replyDw, timeout: timeout, wantBytes: wantBytes, expectReply: expectReply })).then(r => {
        const p = parse(r.body);
        return { found: p.found, sent: p.sent, replied: p.replied, result: p.result, error: p.error, dwData: p.dwData, text: p.text, bytes: wantBytes && p.replied ? b64dec(p.b64) : null, truncated: p.truncated };
      });
    },
    pipe(o = {}) {
      const wantBytes = o.encoding === 'bytes';
      const writeOnly = !!o.writeOnly;
      let reqText = null, reqB64 = null;
      if (o.data != null) reqB64 = b64enc(toBytes(o.data));
      else reqText = o.text == null ? '' : S(o.text);
      return call(id => n.pipe(id, { name: S(o.name ?? ''), text: reqText, b64: reqB64, messageMode: o.messageMode !== false, writeOnly, timeout: o.timeout == null ? 1500 : Number(o.timeout), wantBytes: wantBytes })).then(r => {
        const p = parse(r.body);
        return { found: p.found, ok: p.ok, error: p.error, text: p.text, bytes: wantBytes && p.ok && !writeOnly ? b64dec(p.b64) : null, truncated: p.truncated };
      });
    },
    listPipes: prefix => call(id => n.listPipes(id, S(prefix ?? ''))).then(r => parse(r.body)),
  },
};
const wait = (fn, ms, args, again) => {
  if (typeof fn !== 'function') throw new TypeError('function expected');
  const id = ++seq;
  n.timer(id, Number(ms) || 0, again);
  timers.set(id, { fn, args, again });
  return id;
};
const stop = id => { if (timers.delete(id)) n.untimer(id); };
const show = v => { if (typeof v === 'string') return v; if (v instanceof Error) return `${v.name}: ${v.message}\n${v.stack}`; try { return stringify(v) ?? S(v); } catch { return S(v); } };
const log = l => (...a) => n.log(l, a.map(show).join(' '));
Object.assign(globalThis, {
  desk,
  console: { log: log('info'), info: log('info'), debug: log('info'), warn: log('warn'), error: log('error') },
  setTimeout: (f, ms, ...a) => wait(f, ms, a, false), setInterval: (f, ms, ...a) => wait(f, ms, a, true), clearTimeout: stop, clearInterval: stop,
  fetch: (url, o = {}) => call(id => {
    const h = [];
    for (const [k, v] of Object.entries(o.headers ?? {})) h.push(S(k), S(v));
    const args=[id,S(url),S(o.method??'GET').toUpperCase(),h];
    if (extend && (o.body instanceof ArrayBuffer || ArrayBuffer.isView(o.body))) {
      const v=toBytes(o.body);
      n.fetch(...args,null,v.byteLength===v.buffer.byteLength?v.buffer:v.slice().buffer);
    } else n.fetch(...args,o.body == null ? null : typeof o.body === 'string' ? o.body : stringify(o.body));
  }).then(r => {
    const status=r.code&32767, binary=r.code!==status;
    const read=()=>binary?n.decode(r.body):r.body;
    return {ok:status>=200&&status<300,status,text:async()=>read(),json:async()=>parse(read()),
      ...(extend && {arrayBuffer:async()=>n.bytes(r.body,binary)})};
  }),
});
if(extend) extend({desk,n,i,call,rpc,native,on,services,invoke,sendBus,toBytes});
return {
  event(name, json) {
    const d = parse(json);
    if (name==="response") {
      const q=requests.get(d.seq);
      if(q) {
        requests.delete(d.seq); clearTimeout(q.timeout);
        if(d.error) q.reject(Error(d.error)); else q.resolve(d.value);
      }
      return;
    }
    if(name==="bus") return receiveBus(d);
    if(name==="hide" && overlay)overlay.finish(null);
    if(name==="act" && actions?.has(d.act))return actions.get(d.act)(d);
    if (name === 'act' && commands.has(d.act)) return commands.get(d.act)(d);
    if (name === 'set') Object.assign(desk.settings, d);
    if (name === 'theme') desk.dark = !!d.dark;
    // 一个处理函数出错，其余的照常；超时的中断不会被 catch 拦下
    const back = [];
    for (const f of on.get(name) ?? []) try { back.push(f(d)); } catch (e) { n.fail(e); }
    // 搜索的返回值就是结果，可以是 Promise；什么都没返回算没有结果
    if (name === 'search') Promise.all(back).then(v => n.found(d.n, stringify(v.flatMap(x => x ?? []).slice(0, 6))));
  },
  fire(id) { const t = timers.get(id); if (!t) return; if (!t.again) timers.delete(id); t.fn(...t.args); },
  done(id, ok, code, body) { const c = calls.get(id); calls.delete(id); if (ok) c?.ok({ code, body }); else c?.no(new Error(body)); },
};
})
