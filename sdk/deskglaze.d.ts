/** DeskGlaze API 10. Add a triple-slash reference to this file in main.js. */
type DGPermission = 'net'|'run'|'window'|'media'|'layer'|'layout'|'ipc'|'bus'|'audio'|'clipboard'|'apps'|'files'|'wallpaper'|'island'|'notifications'|'manage'|'devices';
type DGAction = {act:string;text:string};
type DGItem = {text?:string; sub?:string; icon?:string; color?:string; act?:string; value?:string|number; open?:string; args?:string; [k:string]:unknown};
type DGActivity = DGItem & {level?:'active'|'urgent'|'passive'; bare?:boolean; w?:number; draw?:string[]};
type DGSurfacePage = 'home'|'media'|'timer'|'watch'|'jobs'|'files'|'drop'|'devices'|'notifications'|'clipboard'|'audio'|'activity';
type DGPage = {index:number;kind:DGSurfacePage;selected:boolean;active:boolean;id?:string;name?:string;icon?:string;panel?:boolean};
type DGSlot = {
  kind:DGSurfacePage;w:number;h:number;id?:string;text?:string;icon?:string;color?:string|null;value?:number|null;
  canvas?:boolean;cover?:boolean;meter?:boolean;title?:string;lyric?:string|null;left?:number;total?:number;elapsed?:number;
  progress?:number;state?:number;count?:number;camera?:boolean;
};
type DGChrome = {
  context?:{preview:boolean;maximized:boolean;covered:boolean;app:string|null;passing:boolean};
  overview?:{cpu:number;memory:number;files?:number;clipboard?:number;volume?:number|null;jobs?:number;media?:string|null;timer?:number;watch?:number};
  motion?:1;header?:number;tone?:string;
  chrome?:1;kept?:boolean;pages?:DGPage[];parts?:DGSlot[];dots?:DGSlot[];sensor?:{w:number;h:number};
  alert?:{kind:'message'|'volume'|'power';level:number|null;sub:boolean;tip:boolean;h:number};
};
type DGTiming = {ms?:number;curve?:'linear'|'smooth'|'out'|'spring'};
type DGTransition = {
  open?:DGTiming;close?:DGTiming;resize?:DGTiming;page?:DGTiming;
  split?:number;lift?:number;blend?:number;
};
type DGVisual = DGRect & {id?:string;radius?:number;follow?:boolean;unit?:number} & (
  {source?:'canvas';draw:string[]} |
  {source:'media.art'|'media.meter'|'media.words'|`notification.${0|1|2|3|4|5}`;draw?:string[]}
);
type DGPart = {draw?:string[];layers?:DGVisual[];cover?:DGRect;meter?:DGRect};
type DGNavHit = DGRect & ({bind:'pages'|'panel'|'keep'|'prefs'|`page.${number}`;act?:never}|{act:string;bind?:never});
type DGMenuEntry = {when?:DGSurfacePage|'publisher'|'system'|'any'} & (
  {bind:'publisher'|'provider'|'sep';act?:never} |
  {bind:'lead'|'leave'|'hush'|'pages'|'prefs'|'keep';text:string;act?:never} |
  {act:string;text:string;bind?:never}
);
type DGChromeFrame = {
  transition?:DGTransition;layers?:DGVisual[];opacity?:number;blend?:boolean;
  nav?:string[];navHits?:DGNavHit[];labels?:string[];context?:DGMenuEntry[];
  sensor?:string[];parts?:DGPart[];dots?:DGPart[];logos?:(DGRect & {index:number})[];
  alert?:{draw?:string[];icon:DGRect;title:DGRect;sub?:DGRect};
};
type DGSurface = DGChrome & {page:DGSurfacePage;top:number;idle:string[];accent?:string;typography?:boolean;battery?:{level:number;charging:boolean};data?:Record<string,unknown>|null};
type DGRegion = DGRect & ({act:string;bind?:never}|{bind:string;act?:never});
type DGSnapshot = {version:1;surface?:DGSurface;provider:string;rev:number;focus:string;width:number;height:number;expanded:boolean;activities:(DGActivity & {id:string;canvas:boolean})[]};
type DGFrame = DGChromeFrame & {rev:number;status?:string;bodyHeight?:number;body?:string[];controls?:DGRegion[];bg?:string;radius?:number;draw?:string[];compact?:string[];header?:string[];buttons?:(DGRect & {act:string})[]};
type DGControl = DGItem & {tag?:string;type?:string;id?:string;children?:DGControl[];items?:unknown[];onClick?:(e:DGAction)=>void;draw?:string[]};
type DGStats = Record<'cpu'|'mem'|'mem_used'|'mem_total'|'disk_free'|'battery',number|null>;
type DGRect = {x:number;y:number;w:number;h:number};
type DGMedia = {title:string;artist:string;playing:boolean;position:number;duration:number;lyric:string|null};
type DGAudio = {state:[number,boolean]|null;outputs:[string,string,boolean][]};
type DGLayer = Partial<DGRect> & {draw?:string[];screen?:string;level?:'desktop'|'top';hit?:boolean;[k:string]:unknown};
type DGEventMap = {
  act:DGAction; set:Record<string,string>; theme:{dark:boolean}; input:DGAction; islandState:DGSnapshot;
  media:Pick<DGMedia,'title'|'artist'|'playing'>; search:{q:string;n:number}; window:{title:string;exe:string};
  layer:{name:string;type:string;x:number;y:number;button:number;delta:number}; peer:{from:string;data:unknown};
  space:DGRect & {screens:DGRect[]}; show:{}; hide:{}; unload:{}; power:{}; volume:{}; outputs:{}; desktop:{}; network:{}; notifications:{};
};
declare const desk: {
  id:string;instance:string;lang:string;dark:boolean;api:number;settings:Record<string,string>;permissions:readonly DGPermission[];
  on<K extends keyof DGEventMap>(event:K,fn:(e:DGEventMap[K])=>unknown):()=>void;
  on(event:string,fn:(e:any)=>unknown):()=>void;
  bar(value:DGItem|null):void;bar(name:string,value:DGItem|null):void;
  sub(text:string):void;menu(items:DGItem[]):void;panel(value:DGControl[]|DGControl):void;
  island(value:DGActivity|null):void;island(name:string,value:DGActivity|null):void;
  islandHost:{render(frame:DGFrame|null):void;onChange(fn:(s:DGSnapshot)=>void):()=>void;focus(id:string):Promise<boolean>};
  control(value:DGItem|null):void;layer(name:string,value:DGLayer|null):void;
  dock:{item(name:string,value:DGItem|null):void;poke(id:number,value?:{x?:number;y?:number;screen?:string}):void;list():Promise<{id:number;pinned:boolean;running:boolean;name:string}[]>};
  commands:{register(id:string,options:{title:string},fn:(e:DGAction)=>unknown):()=>void};
  events:{on<T=unknown>(name:string,fn:(data:T,from:string)=>void):()=>void;emit(name:string,data:unknown):Promise<number>};
  plugins:{expose(name:string,allow:string[],handler:(data:any,from:string)=>unknown):()=>void;call<T=unknown>(id:string,name:string,data?:unknown):Promise<T>};
  system:{stats():Promise<DGStats>;power():Promise<{saver:boolean;battery:null|{percent:number;charging:boolean;ac:boolean;seconds:number|null;watts:number}}>;
    network():Promise<{kind:'wifi'|'wired'|'offline';down:number;up:number}>;desktop():Promise<{count:number;index:number;dnd:boolean;dark:boolean;fullscreen:boolean}>;
    disk(letter?:string):Promise<{free:number;total:number}>;screens():Promise<(DGRect&{id:string;dpi:number;hz:number;primary:boolean})[]>};
  devices:{microphoneMuted(muted?:boolean):Promise<boolean|null>;radio(device:'wifi'|'bluetooth',on:boolean):Promise<boolean>};
  audio:{get():Promise<DGAudio>;set(opts:{volume?:number;mute?:boolean}):Promise<DGAudio>;output(id:string):Promise<boolean>};
  media:{get():Promise<DGMedia|null>;on(fn:(state:DGEventMap['media'])=>void):()=>void;cover():Promise<{width:number;pixels:number[]}|null>;seek(fraction:number):Promise<boolean>;playPause():void;next():void;previous():void};
  apps:{list():Promise<{id:string;name:string}[]>;launch(id:string):Promise<boolean>};
  windows:{list():Promise<{id:string;title:string;exe:string}[]>;activate(id:string):Promise<boolean>;minimize(id:string):Promise<boolean>;maximize(id:string):Promise<boolean>;restore(id:string):Promise<boolean>;move(id:string,rect:DGRect):Promise<boolean>};
  files:{chooseFolder():Promise<boolean>;releaseFolder():Promise<void>;list():Promise<string[]>;readSelected(name:string):Promise<string>;readText(name:string):Promise<string>;writeText(name:string,value:string):Promise<void>};
  clipboard:{readText():Promise<string>;writeText(value:string):Promise<boolean>};
  wallpaper:{color():Promise<string|null>;set(file:string):Promise<boolean>};
  notification:{show(v:string|DGItem):void;list():Promise<{id:number;app:string;title:string;body:string}[]>};
  ui:{update(id:string,patch:DGControl):boolean;dialog(title:string,items:unknown[]):Promise<unknown>;contextMenu(items:unknown[]):Promise<unknown>;
    window(name:string,o:Partial<DGRect>&{draw?:string[]|((r:DGRect)=>string[]);onEvent?:(e:DGEventMap['layer'])=>void;[k:string]:unknown}):{update(o:object):void;close():void}};
  webview:{open(file:string,w?:number,h?:number):void;close():void};
  open(target:string,args?:string):void;notify(v:string|DGItem):void;readText(name:string):string;run(cmd:string,options?:{timeout?:number}):Promise<string>;
  storage:{get<T=unknown>(key:string,fallback?:T):T;set(key:string,value:unknown):void;remove(key:string):void};
  hints(key:string,options:unknown[]):void;set(key:string,value:unknown):void;send(to:string,value:unknown):void;peers(id?:string):unknown;
  ipc:{copyData(opts:object):Promise<any>;pipe(opts:object):Promise<any>;listPipes(prefix?:string):Promise<string[]>};
};
