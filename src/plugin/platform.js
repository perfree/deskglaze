// Compiled for manifests declaring API 11 and later. Keep state private to this instance.
(function(api) {
'use strict';
const {desk,n,i,call,rpc,on,toBytes}=api;
const api12=i.level>=12;
const key = v => {
  if (typeof v!=='string'|| !/^[a-zA-Z0-9._-]{1,48}$/.test(v)) throw Error('expected a stable id');
  return v;
};
const resource=(op,name='',x=0,y=0,...b)=>call(id=>n.resource(id,op,String(name),x,y,...b)).then(r=>r.body);
const asBuffer=data=>{
  const v=toBytes(data);
  return v.byteLength===v.buffer.byteLength?v.buffer:v.slice().buffer;
};
Object.assign(desk.files,{
  readBytes:name=>resource('read',name).then(b=>n.bytes(b,true)),
  writeBytes:(name,data)=>resource('write',name,0,0,asBuffer(data)).then(()=>{}),
  readDropped:id=>resource('dropped','',id).then(b=>n.bytes(b,true))
});
desk.image={async load(name,w=512,h=w){
  const {width,height,bgra}=JSON.parse(await resource('image',name,w,h));
  return {width,height,pixels:new Uint8Array(n.bytes(bgra,true)),resize:(w,h=w)=>desk.image.load(name,w,h)};
}};
desk.audio.sessions=()=>resource('mixer','{}').then(JSON.parse);
desk.audio.setSession=(id,options)=>resource('mixer',JSON.stringify({...options,id})).then(JSON.parse);
desk.devices.brightness=value=>resource('brightness',value??'').then(JSON.parse);
desk.calendar={events:(from=Date.now(),to=from+7*86400000)=>rpc('calendar',{from,to})};

const sound=(op,opts={})=>call(id=>n.sound(id,JSON.stringify({...opts,op}))).then(r=>Number(r.body));
async function play(op,source,opts) {
  const id=await sound(op,{volume:opts?.volume,loop:!!opts?.loop,source});
  const control=(op,volume)=>sound(op,{id,volume}).then(()=>{});
  return {id,pause:()=>control('pause'),resume:()=>control('resume'),stop:()=>control('stop'),setVolume:v=>control('volume',v)};
}
desk.sound={play:(file,opts)=>play('play',file,opts),beep:tone=>sound('beep',{source:tone??''}).then(()=>{}),stopAll:()=>sound('stopAll').then(()=>{})};
desk.speech={speak:(text,opts)=>play('speak',text,opts)};
const notify=desk.notify;
desk.notify=v=>{
  if(!v?.actions&&!v?.sound&&!v?.id)return notify(v);
  return rpc('notice',{title:v.title,sub:v.sub,icon:v.icon,actions:v.actions,sound:v.sound,id:v.id});
};
desk.notification.update=(id,v)=>rpc('notice',{...v,id:key(id),update:true});
desk.notification.dismiss=id=>rpc('notice',{id:key(id),dismiss:true});
desk.on('@notifySound',({file})=>desk.sound.play(file).catch(console.warn));

const watch=new Set(['system.lock','system.unlock','system.resume','system.suspend','app.started','app.closed',
  'fullscreen.changed','idle.changed','clipboard.changed','device.connected','device.disconnected','dock.itemClicked',
  'dock.itemHovered','calendar.changed','spectrum','drop','plugins.changed']);
const listen=desk.on;
const specSubs=new Set();
const pendingWatches=new Map();
// 只重试尚未同步的最新配置。晚到的失败不能把新订阅撤掉，退订也不能在队列满时丢失。
function syncWatch(name,enabled,opts={}) {
  const prev=pendingWatches.get(name);
  if(prev)clearTimeout(prev.timer);
  const state={delay:60};
  pendingWatches.set(name,state);
  const send=()=>rpc('watch',{name,enabled,...opts}).then(()=>{
    if(pendingWatches.get(name)===state)pendingWatches.delete(name);
  },e=>{
    if(pendingWatches.get(name)!==state)return;
    if(['too many requests','host queue or payload limit','host timeout'].includes(e.message)){
      state.timer=setTimeout(send,state.delay);
      state.delay=Math.min(2000,state.delay*2);
    }else{
      pendingWatches.delete(name);
      console.warn(e);
    }
  });
  send();
}
const specNum=(v,lo,hi,def)=>{
  if(v==null)return def;
  const x=Number(v);
  return Number.isFinite(x)?Math.max(lo,Math.min(hi,Math.round(x))):def;
};
const downBands=(src,n)=>{
  if(src.length<=n)return src.slice();
  const out=new Array(n);
  for(let i=0;i<n;i++){
    const a=Math.floor(i*src.length/n);
    const b=Math.max(a+1,Math.min(src.length,Math.floor((i+1)*src.length/n)));
    let m=0;
    for(let k=a;k<b;k++)if(src[k]>m)m=src[k];
    out[i]=m;
  }
  return out;
};
const onSpecEvent=d=>{
  if(!d||!Array.isArray(d.bands))return;
  const now=Date.now();
  const bl=d.bands.length,bands=new Array(bl);
  for(let i=0;i<bl;i++)bands[i]=d.bands[i]*0.001;
  let wave=[];
  if(Array.isArray(d.wave)&&d.wave.length){
    const wl=d.wave.length;
    wave=new Array(wl);
    for(let i=0;i<wl;i++)wave[i]=d.wave[i]*0.001;
  }
  for(const s of [...specSubs]){
    if(!specSubs.has(s)||bl<s.bands||(!d.silent&&now+2<s.due))continue;
    const gap=1000/s.fps;
    s.due=d.silent?0:(s.due+gap<=now?now+gap:s.due+gap);
    try{
      const result=s.fn({...d,bands:downBands(bands,s.bands),wave:s.wave?wave.slice():[]});
      if(result?.then)Promise.resolve(result).catch(n.fail);
    }catch(e){n.fail(e);}
  }
};
if(api12)listen('spectrum.detail',onSpecEvent);
function syncSpec(){
  let bands=8,fps=1,wave=false;
  for(const s of specSubs){bands=Math.max(bands,s.bands);fps=Math.max(fps,s.fps);wave||=s.wave;}
  syncWatch('spectrum.detail',specSubs.size>0,{bands,fps,wave});
}
function watchSpectrum(opts,fn){
  if(!api12)throw Error('requires API 12');
  if(!desk.permissions.includes('spectrum'))throw Error('permission denied');
  if(typeof fn!=='function')throw TypeError('function expected');
  const sub={
    bands:specNum(opts?.bands,8,256,64), fps:specNum(opts?.fps,1,60,60),
    wave:!!opts?.wave&&desk.permissions.includes('waveform'), due:0, fn
  };
  specSubs.add(sub);
  syncSpec();
  return ()=>{if(specSubs.delete(sub))syncSpec();};
}
desk.on=(name,a,b)=>{
  if(name==='spectrum'&&a&&typeof a==='object')return watchSpectrum(a,b);
  const snapshot=name==='media.progress'||name==='layer.visibility';
  if(snapshot){
    if(!api12)throw Error('requires API 12');
    if(!desk.permissions.includes(name==='media.progress'?'media':'layer'))throw Error('permission denied');
  }
  const first=!on.get(name)?.length, off=listen(name,a);
  if(snapshot||(first&&watch.has(name)))syncWatch(name,true);
  let active=true;
  return ()=>{
    if(!active)return;
    active=false;
    off();
    if((snapshot||watch.has(name))&&!on.get(name)?.length)syncWatch(name,false);
  };
};
desk.media.onSpectrum=(a,b)=>typeof a==='function'?desk.on('spectrum',a):watchSpectrum(a,b);
if(api12)desk.media.onProgress=fn=>desk.on('media.progress',fn);
const expose=desk.plugins.expose;
desk.plugins.expose=(name,allow,handler,version=1)=>{
  key(name);
  if(!Number.isSafeInteger(version)||version<1||version>65535||!Array.isArray(allow)||allow.length>32)throw Error('invalid service');
  const off=expose(name,allow,handler,version);
  const ready=rpc('service',{name,allow,version});
  ready.catch(console.warn);
  const release=async()=>{if(!off())return false;return rpc('service',{name,remove:true});};
  release.ready=ready;
  return release;
};
desk.plugins.discover=(name='',minVersion=1)=>rpc('discover',{name,minVersion});
desk.plugins.connect=async(name,minVersion=1,id)=>{
  const matches=await desk.plugins.discover(key(name),minVersion);
  const match=matches.find(m=>!id||id===m.id);
  if(!match)throw Error('no compatible service');
  return {...match,call:data=>desk.plugins.call(match.id,name,data,match.version)};
};
let seq=0;
const streams=new Map();
function stream(op,url,handlers={}){
  const id=++seq;
  n.stream(op,id,String(url));
  const conn={close:()=>n.stream('close',id,''),send:text=>n.stream('send',id,String(text))};
  streams.set(id,{handlers,conn});
  return conn;
}
listen('@stream',({kind,id,data})=>{
  const entry=streams.get(id);
  if(!entry)return;
  const {handlers,conn}=entry;
  if(kind==='close'){streams.delete(id);handlers.close?.(data);}
  else if(kind==='open')handlers.open?.(conn);
  else handlers.message?.(kind==='binary'?n.bytes(data,true):data);
});
desk.net={webSocket:(url,handlers)=>stream('ws',url,handlers),sse:(url,handlers)=>stream('sse',url,handlers)};

// Tables share the atomic, debounced storage file. Copy out values to keep queries side-effect free.
const clone=v=>JSON.parse(JSON.stringify(v));
desk.db={table(name){
  const slot='@table/'+key(name),rows=()=>desk.storage.get(slot,[]);
  return {
    get:id=>clone(rows().find(x=>x.id===id)??null),
    put(row){
      if(!row||!['number','string'].includes(typeof row.id))throw Error('row id required');
      const list=rows().slice(),i=list.findIndex(x=>x.id===row.id);
      if(i<0&&list.length>=4096)throw Error('row limit');
      list[i<0?list.length:i]=clone(row);desk.storage.set(slot,list);
    },
    remove:id=>desk.storage.set(slot,rows().filter(x=>x.id!==id)),
    query:(where={},limit=100)=>clone(rows().filter(x=>Object.keys(where).every(k=>where[k]===x[k])).slice(0,Math.max(0,Math.min(limit,4096)))),
    clear:()=>desk.storage.remove(slot)
  };
}};
let messages={};
desk.i18n={
  register:locales=>{messages=locales;},
  t:(id,params={})=>String(messages[desk.lang]?.[id]??(desk.lang==="zh-TW"?messages.zh?.[id]:undefined)??messages.en?.[id]??id).replace(/\{(\w+)\}/g,(m,k)=>Object.hasOwn(params,k)?String(params[k]):m)
};

// One timer for all registered deadlines. Restore callbacks by stable id on load.
const plans=new Map();
let alarm;
const nextDate=(time,days)=>{
  if(!/^([01]\d|2[0-3]):[0-5]\d$/.test(time)||!days.some(d=>Number.isInteger(d)&&d>=0&&d<=6))throw Error('invalid local schedule');
  const [h,m]=time.split(':').map(Number),now=Date.now();
  for(let i=0;i<=7;i++){
    const t=new Date(now);t.setDate(t.getDate()+i);t.setHours(h,m,0,0);
    if(+t>now&&days.includes(t.getDay()))return +t;
  }
};
function arm(){
  clearTimeout(alarm);
  if(!plans.size)return;
  const due=Math.min(...Array.from(plans.values(),p=>p.at));
  alarm=setTimeout(tick,Math.max(0,Math.min(3600000,due-Date.now())));
}
function tick(){
  const now=Date.now();
  for(const [id,p] of [...plans]){
    if(p.at>now||plans.get(id)!==p)continue;
    const due=p.at;
    if(p.time){p.at=nextDate(p.time,p.days);desk.storage.set('@alarm/'+id,{...p,fn:undefined});}
    else {plans.delete(id);desk.storage.remove('@alarm/'+id);}
    if(!p.skip||now-due<60000)Promise.resolve().then(()=>p.fn({id,due})).catch(console.error);
  }
  arm();
}
function plan(id,rule,fn,opts){
  key(id);
  if(typeof fn!=='function'||(!plans.has(id)&&plans.size>=64))throw Error('invalid callback or schedule limit');
  const slot='@alarm/'+id,old=desk.storage.get(slot);
  const p={...rule,skip:opts?.missed==='skip'};
  if(rule.time)p.at=nextDate(rule.time,rule.days);
  if(!Number.isSafeInteger(p.at)||p.at<0)throw Error('invalid timestamp');
  if(old&&rule.time&&rule.time===old.time&&JSON.stringify(rule.days)===JSON.stringify(old.days))p.at=old.at;
  desk.storage.set(slot,p);plans.set(id,{...p,fn});arm();
  return ()=>desk.schedule.cancel(id);
}
desk.schedule={
  at:(id,at,fn,o)=>plan(id,{at:Number(at)},fn,o),
  daily:(id,time,fn,o)=>plan(id,{time,days:[0,1,2,3,4,5,6]},fn,o),
  weekly:(id,days,time,fn,o)=>plan(id,{time,days:[...days]},fn,o),
  restore(id,fn){const rule=desk.storage.get('@alarm/'+key(id));if(!rule)return false;plan(id,rule,fn,{missed:rule.skip?'skip':'fire'});return true;},
  cancel(id){desk.storage.remove('@alarm/'+key(id));plans.delete(id);arm();}
};
listen('power',()=>{if(plans.size)tick();});

// Coalesce all layer updates due on one tick, keep animation work proportional to active layers.
const layer=desk.layer,states=new Map(),motions=new Map();
let timer,space;
function schedule(){
  clearTimeout(timer);
  let next=Infinity;
  for(const motion of motions.values())if(!blocked(motion))next=Math.min(next,motion.next);
  if(next!==Infinity)timer=setTimeout(frame,Math.max(0,next-Date.now()));
}
const environment=m=>space?.screens?.find(s=>s.id===states.get(m.name)?.screen)??space;
const blocked=m=>!environment(m)?false:environment(m).full;
listen('space',s=>{space=s;if(motions.size)schedule();});
function frame(){
  const now=Date.now();
  for(const [name,m] of motions){
    if(blocked(m)||now<m.next)continue;
    const env=environment(m);
    const t=Math.max(0,now-m.start);
    const interval=Math.max(1000/m.fps,env?.saver||env?.idle?125:1000/Math.max(1,env?.hz||60));
    m.next=now+Math.round(interval);
    try{
      const patch=m.step(t);
      if(patch){layer(name,patch);Object.assign(states.get(name),patch);}
      if(t>=m.duration){motions.delete(name);m.resolve(true);}
    }catch(e){motions.delete(name);m.reject(e);}
  }
  schedule();
}
function cancel(name){
  const old=motions.get(name);
  if(old){motions.delete(name);old.resolve(false);schedule();}
}
desk.layer=(name,v)=>{
  name=String(name);
  if(v==null){cancel(name);states.delete(name);}
  else{
    if(!states.has(name)&&states.size>=64)throw Error('layer limit');
    const s=states.get(name)??{x:0,y:0,rotate:0,scale:1,opacity:1};
    for(const k of ['x','y','w','h','scale','rotate','opacity','screen'])if(k in v)s[k]=v[k];
    states.set(name,s);
  }
  layer(name,v);
};
function run(name,duration,fps,step){
  cancel(name);
  if(!states.has(name)||!Number.isFinite(fps)||fps<=0)throw Error('create layer first and supply a valid fps');
  return new Promise((resolve,reject)=>{
    motions.set(name,{name,duration,fps:Math.min(fps,120),step,resolve,reject,start:Date.now(),next:0});
    schedule();
  });
}
desk.layer.animate=(name,target,opts={})=>{
  const start={...states.get(name)},duration=Number(opts.duration??300),keys=Object.keys(target);
  if(!Number.isFinite(duration)||duration<0||keys.some(k=>!['x','y','scale','rotate','opacity'].includes(k)||!Number.isFinite(target[k])))throw Error('invalid animation');
  return run(name,duration,opts.fps??60,t=>{
    const u=duration?Math.min(t/duration,1):1;
    const k=u===1?1:opts.easing==='spring'?1-Math.exp(-6*u)*Math.cos(10*u):opts.easing==='linear'?u:opts.easing==='out'?1-(1-u)**3:u*u*(3-2*u);
    return Object.fromEntries(keys.map(a=>[a,start[a]+(target[a]-start[a])*k]));
  });
};
if(api12)desk.layer.onVisibility=fn=>desk.on('layer.visibility',fn);
desk.animation={cancel,sprite(name,{image,columns,rows=1,fps=12,loop=false}){
  const count=columns*rows,s=states.get(name);
  if(!s?.w||!s.h||!Number.isInteger(count)||count<1||count>1024||!Number.isInteger(rows)||!Number.isInteger(columns)||rows<1||columns<1||columns>64||rows>64)throw Error('sprite dimensions');
  return run(name,loop?Infinity:1000*count/fps,fps,t=>{
    const i=Math.floor(t*fps/1000);
    return {draw:['sprite 0 0 '+s.w+' '+s.h+' '+columns+' '+rows+' '+(loop?i%count:Math.min(i,count-1))+' '+image]};
  });
}};
})
