//! Requests from a running instance. The main process authenticates the sender;
//! no plugin supplies the source id or executes arbitrary host commands.
use crate::app::{App, APPS};
use serde_json::{Value as V,json};
use super::key;

impl App {
    pub fn plugin_requests(&mut self) {
        for (id,req) in std::mem::take(&mut self.plugins.requests) {
            let Some(seq)=req["seq"].as_u64() else {continue};
            let result=self.plugin_request(&id,&req);
            let payload=match result {
                Ok(value)=>json!({"seq":seq,"value":value}),
                Err(error)=>json!({"seq":seq,"error":error})
            };
            let mut data=payload.to_string();
            if data.len()>256*1024 {data=json!({"seq":seq,"error":"size limit"}).to_string();}
            self.plugins.live.event(&id,"response",&data);
        }
    }
    fn plugin_request(&mut self,id:&str,req:&V)->Result<V,&'static str> {
        let p=self.plugins.list.iter().find(|p|p.on && p.id==id && !p.too_new()).ok_or("inactive")?;
        let require=|perm:&str|if p.may(perm){Ok(())}else{Err("permission denied")};
        let arg=&req["arg"];
        let string=||arg.as_str().ok_or("expected string");
        match req["method"].as_str().unwrap_or("") {
            "islandFocus"=>{
                require("island")?;
                if self.plugins.isle().is_none_or(|provider|provider.id!=id) {return Err("inactive provider");}
                return Ok(json!(self.focus_activity(string()?)))
            }
            "stats"=>{
                if let Some((_,value))=self.plugins.stats.as_ref().filter(|s|s.0.elapsed().as_millis()<500) {return Ok(value.clone());}
                let mut info=json!({});
                for k in ["cpu","mem","mem_used","mem_total","disk_free","battery"] {
                    info[k]=json!(self.plugins.s.var(k,"").and_then(|v|v.parse::<f64>().ok()));
                }
                self.plugins.stats=Some((std::time::Instant::now(),info.clone()));
                return Ok(info)
            }
            "cover"=>{
                require("media")?;
                let pixels=crate::media::get(|n|n.cover.as_ref().map(|(w,b)| {
                    let size=(*w as usize).max(1);
                    let step=size.div_ceil(48);
                    let mut rgb=Vec::new();
                    for y in (0..size).step_by(step) {for x in (0..size).step_by(step) {
                        let j=(y*size+x)*4;
                        if let Some(c)=b.get(j..j+3) {rgb.push((c[2] as u32)<<16 | (c[1] as u32)<<8 | c[0] as u32);}
                    }}
                    json!({"width":size.div_ceil(step),"pixels":rgb})
                })).flatten();
                return Ok(json!(pixels))
            }
            "media"=>{require("media")?;return Ok(crate::media::get(|n|json!({"title":n.title,"artist":n.artist,"position":n.position(),"duration":n.dur,"playing":n.playing,"lyric":n.lyric().0})).unwrap_or(V::Null))}
            "seek"=>{require("media")?;crate::media::seek(arg.as_f64().ok_or("position")?.clamp(0.,1.));}
            "audio"=>{require("audio")?;let a=self.audio.as_ref().ok_or("audio unavailable")?;
                if let Some(v)=arg["volume"].as_f64(){a.set(v as f32);}
                if let Some(v)=arg["mute"].as_bool(){a.mute(v);}
                return Ok(json!({"state":a.get(),"outputs":a.outputs()}))}
            "output"=>{require("audio")?;
                let id=string()?.to_owned();
                if !self.audio.as_ref().is_some_and(|a|a.outputs().iter().any(|o|o.0==id)){return Err("unknown device");}
                self.bg(move ||{crate::sys::set_output(&id);});
            }
            "network"=>{
                let (down,up)=self.plugins.s.net("");
                return Ok(json!({"kind":match self.st.net {crate::sys::Net::Off=>"offline",crate::sys::Net::Wifi=>"wifi",crate::sys::Net::Wired=>"wired"},"down":down,"up":up}))
            }
            "desktop"=>return Ok(json!({"count":self.st.desks.0,"index":self.st.desks.1,"dark":self.g.dark,"dnd":self.cfg.dnd,"fullscreen":self.full})),
            "dock"=>{require("layout")?;return Ok(V::Array(self.dock.items.iter().take(128).map(|a|json!({"id":crate::dock::tag_of(&a.key),"pinned":a.pinned,"running":!a.wins.is_empty(),"name":if p.may("window"){a.name.as_str()}else{""}})).collect()))}
            "windowOp"=>{
                require("manage")?;
                let h=arg["id"].as_str().and_then(|v|v.parse::<isize>().ok()).ok_or("window")?;
                if !self.wins.iter().any(|w| w.hwnd==h && !w.away) { return Err("unknown window"); }
                use windows::Win32::UI::WindowsAndMessaging::*;
                let hwnd=windows::Win32::Foundation::HWND(h as _);
                match arg["action"].as_str() {
                    Some("minimize")=>crate::tasks::minimize(h),
                    Some("maximize"|"restore")=>unsafe {let _=ShowWindowAsync(hwnd,if arg["action"]=="restore"{SW_RESTORE}else{SW_MAXIMIZE});},
                    Some("move")=>{
                        let val=|k:&str,min,max|arg[k].as_i64().map(|v|v.clamp(min,max) as i32).ok_or("invalid rectangle");
                        unsafe { SetWindowPos(hwnd,None,val("x",-65536,65536)?,val("y",-65536,65536)?,val("w",100,16384)?,val("h",80,16384)?,SWP_ASYNCWINDOWPOS|SWP_NOACTIVATE|SWP_NOZORDER).map_err(|_|"move failed")?; }
                    }
                    _=>return Err("unknown window action")
                }
            }
            "windows"=>{require("manage")?;return Ok(V::Array(self.wins.iter().take(200).map(|w|json!({"id":w.hwnd.to_string(),"title":w.title,"exe":w.exe})).collect()))}
            "activate"=>{require("manage")?;let h=string()?.parse().map_err(|_|"window")?;
                if !self.wins.iter().any(|w|w.hwnd==h){return Err("unknown window");}
                crate::tasks::activate(h);}
            "apps"=>{require("apps")?;return Ok(V::Array(APPS.lock().unwrap().iter().take(512).map(|a|json!({"id":a.target,"name":a.name})).collect()))}
            "launch"=>{require("apps")?;let k=string()?;
                let a=APPS.lock().unwrap().iter().find(|a|a.target==k).cloned().ok_or("unknown app")?;
                crate::tasks::launch(&a.target,"");}
            "notifications"=>{require("notifications")?;return Ok(V::Array(crate::notify::LIST.lock().unwrap().iter().take(32).map(|n|json!({"id":n.id,"app":n.app,"title":n.title,"body":n.body})).collect()))}
            "wallpaper"=>{require("wallpaper")?;return Ok(json!(crate::wall::get().map(|w|format!("#{:06X}",w.tone))))}
            "bus"=>{
                require("bus")?;
                let name=arg["name"].as_str().filter(|s|key(s)).ok_or("invalid name")?;
                let kind=arg["kind"].as_str().filter(|s|matches!(*s,"event"|"call"|"reply")).ok_or("invalid kind")?;
                let to=arg["to"].as_str().unwrap_or("");
                let data=json!({"from":id,"name":name,"kind":kind,"data":arg["data"],"token":arg["token"]}).to_string();
                let mut count=0;
                for q in self.plugins.list.iter().filter(|q|q.on && q.may("bus") && q.id!=id && (q.id==to || kind=="event" && to=="*")) {
                    if self.plugins.live.has(&q.id) {
                        self.plugins.live.event(&q.id,"bus",&data);
                        count+=1;
                    }
                }
                return Ok(json!(count))
            }
            _=>return Err("unknown method")
        }
        Ok(V::Bool(true))
    }
}
