//! 正在播放：订阅系统媒体会话事件，网易云没有会话时补读本地状态；没有插件用到且窗口预览没打开时线程不启动。
//! 歌词优先用播放器自己的：QQ 音乐读它本地的歌词缓存（qrc.rs），网易云按它日志里的歌曲编号取（ncm.rs，进度和时长也从那里来）；
//! 其余的找本地 lyrics\歌手 - 歌名.lrc；插件写明 lyrics=online 时才联网查询（QQ 音乐、酷狗、lrclib.net）并缓存到本地。
use crate::tasks::Pixels;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows::Foundation::TypedEventHandler;
use windows::Media::Control::*;
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

type Session = GlobalSystemMediaTransportControlsSession;
type Manager = GlobalSystemMediaTransportControlsSessionManager;

#[derive(Clone, Default)]
pub struct Now {
    pub title: String,
    pub artist: String,
    pub playing: bool,
    /// 秒；at 时刻的播放位置
    pos: f64,
    pub dur: f64,
    at: Option<Instant>,
    /// 播放器上次上报的 (位置, 上报时刻)，没变就说明它没有新消息
    raw: (i64, i64),
    /// 切歌时上一首放到了哪里：有的播放器（QQ 音乐）切歌后会把旧位置再报一次，不能当成新歌的进度
    old: Option<(f64, Instant)>,
    pub cover: Option<Pixels>,
    cover_hash: u64,
    /// 换歌或封面更新时递增
    pub rev: u64,
    lyrics: Vec<(f64, String)>,
    pub lyrics_pending: bool,
    words: timed::Words,
    /// 封面主色；播放器是否允许拖进度；播放器的应用标识
    pub tone: u32,
    pub seek: bool,
    pub controls: Option<[bool; 3]>,
    pub app: String,
    /// 网易云未注册系统会话时的本地来源（进程、歌曲编号、缓存封面）
    local: Option<(u32, String, Option<PathBuf>)>,
    /// 播放器说这是视频。浏览器总说是音乐，分不出来
    pub video: bool,
    /// 播放器没报标题，title 是拿应用名顶上的
    plain: bool,
}
/// 在播放却没有标题，等这么久才拿应用名顶上：有的播放器换歌时会先清空标题，马上顶上会闪一下
const BLANK: Duration = Duration::from_millis(1500);
/// 没有标题时怎么办
#[derive(PartialEq, Debug)]
enum Stand { Show, Wait(Duration), Hide }
/// shown：已经顶上了，暂停也留着，好再点继续；since：标题空了多久
fn stand(playing: bool, shown: bool, since: Duration) -> Stand {
    if shown || playing && since >= BLANK { Stand::Show } else if playing { Stand::Wait(BLANK - since) } else { Stand::Hide }
}
/// 播放器的 Shell 路径和名字，和系统的播放卡片一样
fn target_of(app: &str) -> String {
    crate::tasks::aumid_exe(app).unwrap_or_else(|| format!("shell:AppsFolder\\{app}"))
}
pub fn label(app: &str) -> String {
    crate::tasks::display_name(&target_of(app)).filter(|s| !s.trim().is_empty()).unwrap_or_else(|| bare(app))
}
/// 问不到名字时，从应用标识里取一个能看的
fn bare(app: &str) -> String {
    let s = app.rsplit(['\\', '/']).next().unwrap_or("").split(['!', '_']).next().unwrap_or("");
    s.strip_suffix(".exe").or(s.strip_suffix(".EXE")).unwrap_or(s).to_string()
}

static NOW: Mutex<Option<Now>> = Mutex::new(None);
static ACTIVE: Mutex<Option<Session>> = Mutex::new(None);
/// 所有 SMTC 会话的快照，供窗口预览按应用各自匹配；只由后台媒体线程刷新
#[derive(Clone)]
struct Entry { s: Session, app: String, exe: Option<String>, playing: bool, cover: bool, skip: bool }
static LIST: Mutex<Vec<Entry>> = Mutex::new(Vec::new());
static TX: Mutex<Option<Sender<Msg>>> = Mutex::new(None);
/// 媒体线程代次：每次停止或新建线程都递增，旧线程只能清理/写入自己这一代
static GEN: AtomicU64 = AtomicU64::new(0);
/// 代次变更与缓存提交/退出清理共享的锁；耗时 COM 调用在锁外做。锁序只许 GEN_LOCK -> NOW/ACTIVE/LIST
static GEN_LOCK: Mutex<()> = Mutex::new(());
static UI: AtomicIsize = AtomicIsize::new(0);
static LYRICS: AtomicBool = AtomicBool::new(false);
static ONLINE: AtomicBool = AtomicBool::new(false);
static PLUG_ON: AtomicBool = AtomicBool::new(false);
static PREVIEW_ON: AtomicBool = AtomicBool::new(false);

#[derive(PartialEq)]
enum Msg { Session, Props, State, Poll, /** 歌词查到了：(歌, 歌词) */ Lyric(String, timed::Sheet), Seek(f64), Stop }

/// 按启用的插件决定歌词与联网需求；线程开关由插件和窗口预览共同决定
pub fn want(on: bool, lyrics: bool, online: bool, ui: HWND) {
    let changed = PLUG_ON.swap(on, Relaxed) != on;
    let more = (lyrics && !LYRICS.swap(lyrics, Relaxed)) | (online && !ONLINE.swap(online, Relaxed));
    LYRICS.store(lyrics, Relaxed);
    ONLINE.store(online, Relaxed);
    sync(ui, more || changed);
}

/// 窗口预览打开期间也要拿播放/暂停状态；和插件各自记需求，互不抢开关
pub fn want_preview(on: bool, ui: HWND) {
    PREVIEW_ON.store(on, Relaxed);
    sync(ui, false);
}

fn sync(ui: HWND, more: bool) {
    UI.store(ui.0 as isize, Relaxed);
    let on = PLUG_ON.load(Relaxed) || PREVIEW_ON.load(Relaxed);
    let mut tx = TX.lock().unwrap();
    match (&*tx, on) {
        (Some(t), false) => { let _g = GEN_LOCK.lock().unwrap(); GEN.fetch_add(1, Relaxed); let _ = t.send(Msg::Stop); *tx = None; *NOW.lock().unwrap() = None; *ACTIVE.lock().unwrap() = None; LIST.lock().unwrap().clear(); }
        (Some(t), true) if more => { let _ = t.send(Msg::Session); }
        (None, true) => {
            let gen = { let _g = GEN_LOCK.lock().unwrap(); GEN.fetch_add(1, Relaxed) + 1 };
            let (t, r) = channel();
            let me = t.clone();
            if std::thread::Builder::new().stack_size(512 * 1024).spawn(move || work(me, r, gen)).is_ok() { *tx = Some(t); }
        }
        _ => {}
    }
}

/// 自检用：假装正在播放
#[cfg(feature = "shot")]
static FAKE: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "shot")]
pub fn fake(playing: bool) {
    FAKE.store(true, Relaxed);
    let px: Vec<u8> = (0..64 * 64).flat_map(|i| { let (x, y) = (i % 64, i / 64); [(200 - x * 2) as u8, (60 + y) as u8, (x * 3 + 40) as u8, 255] }).collect();
    *NOW.lock().unwrap() = Some(Now {
        title: if std::env::var_os("DESKGLAZE_DPI").is_some() { "星光旅行" } else { "星光旅行 | icon=x" }.into(), artist: "示例歌手".into(), playing, pos: 62.0, dur: 269.0, at: Some(Instant::now()), cover: Some((64, px)), rev: 7,
        lyrics: vec![(60.0, "这里显示正在唱的歌词".into()), (68.0, "下一句歌词会提前出现在这里".into()), (76.0, "再下一句".into())], tone: 0xC85A3C, seek: true, app: "QQMusic.exe".into(), video: false, ..Default::default()
    });
    tell();
}

/// 隔离自检只用指定的播放器样本，不控制真实播放器。
#[cfg(feature = "shot")]
pub fn word_fixture(app: &str) {
    let (app, id) = match app {
        "ncm" => ("cloudmusic.exe", Some("316100")),
        "qq" => ("Tencent.QQMusic", None),
        "kugou" => ("KuGou.exe", None),
        _ => return,
    };
    FAKE.store(true, Relaxed);
    let (lines, words) = lyrics(app, "Artist", "Track", 180., id);
    let pos = lines.iter().zip(words.iter()).find(|(l,w)| l.0 > 10. && w.len() > 1).map_or(1., |(l,_)| l.0);
    *NOW.lock().unwrap() = Some(Now { title:"Track".into(), artist:"Artist".into(), playing:true, app:app.into(),
        at:Some(Instant::now()), pos, dur:300., lyrics:lines, words, ..Default::default() });
    tell();
}

pub fn get<R>(f: impl FnOnce(&Now) -> R) -> Option<R> { NOW.lock().unwrap().as_ref().map(f) }
/// 当前正在监听的媒体会话（可能是同应用里带封面的插件会话，而非系统默认会话）
pub fn session() -> Option<Session> { ACTIVE.lock().unwrap().clone() }
/// 跳到某处，k 为 0..1
pub fn seek(k: f64) {
    // 先按新位置显示，播放器稍后上报的真实位置会再校正
    if let Some(n) = NOW.lock().unwrap().as_mut() { (n.pos, n.at) = (k * n.dur, Some(Instant::now())); }
    if let Some(t) = &*TX.lock().unwrap() { let _ = t.send(Msg::Seek(k)); } }
pub fn playing() -> bool { get(|n| n.playing).unwrap_or(false) }

impl Now {
    pub fn local_pid(&self) -> Option<u32> { self.local.as_ref().map(|s| s.0) }
    pub fn position(&self) -> f64 {
        let p = self.pos + if self.playing { self.at.map(|a| a.elapsed().as_secs_f64()).unwrap_or(0.0) } else { 0.0 };
        if self.dur > 0.0 { p.clamp(0.0, self.dur) } else { p.max(0.0) }
    }
    pub fn word_progress(&self) -> Option<(&str, usize, usize, f32)> {
        let pos = self.position();
        let (lines, i) = self.lines_at(pos);
        let i = i?;
        let (start, end, ratio) = timed::progress(self.words.get(i)?, pos)?;
        Some((&lines[i].1, start, end, ratio))
    }
    pub fn name(&self) -> String { if self.artist.is_empty() { self.title.clone() } else { format!("{} - {}", self.title, self.artist) } }
    /// 全部歌词和正在唱的是第几句
    pub fn lines(&self) -> (&[(f64, String)], Option<usize>) { self.lines_at(self.position()) }
    fn lyric_time(&self, p: f64) -> f64 { if self.words.is_empty() { p + 0.15 } else { p } }
    pub fn lines_at(&self, p: f64) -> (&[(f64, String)], Option<usize>) { (&self.lyrics, self.lyrics.partition_point(|l| l.0 <= self.lyric_time(p)).checked_sub(1)) }
    /// (当前这句歌词, 距离下一句的秒数)
    pub fn lyric(&self) -> (Option<&str>, Option<f64>) {
        let p = self.lyric_time(self.position());
        let i = self.lyrics.partition_point(|l| l.0 <= p);
        (i.checked_sub(1).map(|i| self.lyrics[i].1.as_str()).filter(|s| !s.is_empty()), self.lyrics.get(i).map(|l| l.0 - p))
    }
}
pub fn mmss(s: f64) -> String { format!("{}:{:02}", s as u64 / 60, s as u64 % 60) }

fn tell() { unsafe { let _ = PostMessageW(Some(HWND(UI.load(Relaxed) as _)), crate::WM_NOTE, WPARAM(crate::NOTE_MEDIA), LPARAM(0)); } }

struct Watch { s: Session, t: [i64; 3] }
impl Watch {
    fn new(s: Session, tx: &Sender<Msg>) -> Watch {
        let (a, b, c) = (tx.clone(), tx.clone(), tx.clone());
        let t = [
            s.MediaPropertiesChanged(&TypedEventHandler::new(move |_, _| { let _ = a.send(Msg::Props); Ok(()) })).unwrap_or(0),
            s.PlaybackInfoChanged(&TypedEventHandler::new(move |_, _| { let _ = b.send(Msg::State); Ok(()) })).unwrap_or(0),
            s.TimelinePropertiesChanged(&TypedEventHandler::new(move |_, _| { let _ = c.send(Msg::State); Ok(()) })).unwrap_or(0),
        ];
        Watch { s, t }
    }
}
impl Drop for Watch {
    fn drop(&mut self) {
        let _ = self.s.RemoveMediaPropertiesChanged(self.t[0]);
        let _ = self.s.RemovePlaybackInfoChanged(self.t[1]);
        let _ = self.s.RemoveTimelinePropertiesChanged(self.t[2]);
    }
}

/// 会话封面流非空；用于在同应用的多个 SMTC 会话之间挑带封面的那个
fn has_cover(s: &Session) -> bool {
    s.TryGetMediaPropertiesAsync().ok().and_then(|o| o.join().ok())
        .and_then(|p| p.Thumbnail().ok())
        .and_then(|t| t.OpenReadAsync().ok()?.join().ok())
        .and_then(|st| st.Size().ok())
        .is_some_and(|n| n > 0)
}

mod players;
mod soda;
pub(crate) mod timed;
mod sources;

pub(crate) fn roaming() -> Option<PathBuf> {
    use windows::Win32::UI::Shell::*;
    // 体验版有自己的 APPDATA，播放器仍写入当前用户的漫游目录。
    unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_RoamingAppData, KF_FLAG_DEFAULT, None).ok()?;
        let path = p.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as _));
        path.map(PathBuf::from)
    }
}
pub use players::player_id;

fn priority(playing: bool, current: bool, cover: bool, skip: bool) -> (bool, bool, bool, bool) {
    (playing, current, cover, skip)
}

/// 正在播放优先，同状态下优先系统当前应用。保留快照下标作为会话身份。
fn pick_from_list(m: &Manager) -> Option<(usize, Session)> {
    let current = m.GetCurrentSession().ok().and_then(|s| s.SourceAppUserModelId().ok()).map(|s| player_id(&s.to_string())).unwrap_or_default();
    let list = LIST.lock().unwrap();
    list.iter().enumerate().max_by_key(|(i,e)| {
        (priority(e.playing, !current.is_empty() && player_id(&e.app) == current, e.cover, e.skip), std::cmp::Reverse(*i))
    }).map(|(i,e)| (i, e.s.clone()))
}

fn entry_matches(e: &Entry, exe: &str, aumid: &str) -> bool {
    crate::popup::media_win_matches(&e.app, exe, aumid) || e.exe.as_deref().is_some_and(|p| p.eq_ignore_ascii_case(exe))
}

fn best_entry<'a>(list: &'a [Entry], exe: &str, aumid: &str) -> Option<&'a Entry> {
    list.iter().filter(|e| entry_matches(e, exe, aumid)).max_by_key(|e| priority(e.playing, true, e.cover, e.skip))
}

/// 预览窗口所属应用是否有 SMTC 会话；有则返回其播放状态（不要求它是系统当前会话）
pub fn for_win(exe: &str, aumid: &str) -> Option<bool> {
    best_entry(&LIST.lock().unwrap(), exe, aumid).map(|e| e.playing)
}

/// 把命令发给这个窗口匹配到的最佳会话；该会话拒绝或不支持时，仅当系统当前会话也属于这个应用才退回全局媒体键
pub fn win_cmd(exe: &str, aumid: &str, c: u8) {
    let s = best_entry(&LIST.lock().unwrap(), exe, aumid).map(|e| e.s.clone());
    let ok = s.is_some_and(|s| command(&s, c));
    if !ok && crate::sys::current_media_for(exe, aumid) { crate::sys::media_key(c); }
}

pub fn command(s: &Session, c: u8) -> bool {
    match c {
        0 => s.TrySkipPreviousAsync(),
        1 => {
            let info = s.GetPlaybackInfo().ok();
            let controls = info.as_ref().and_then(|i| i.Controls().ok());
            let playing = info.and_then(|i| i.PlaybackStatus().ok()) == Some(GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing);
            match controls {
                Some(c) if playing && c.IsPauseEnabled().unwrap_or(false) => s.TryPauseAsync(),
                Some(c) if !playing && c.IsPlayEnabled().unwrap_or(false) => s.TryPlayAsync(),
                _ => s.TryTogglePlayPauseAsync(),
            }
        }
        _ => s.TrySkipNextAsync(),
    }.and_then(|o| o.join()).unwrap_or(false)
}

fn list_sig(v: &[Entry]) -> Vec<(String, bool, bool, bool)> { v.iter().map(|e| (e.app.clone(), e.playing, e.cover, e.skip)).collect() }

/// full 时重读封面流；平时只刷播放状态和切歌支持标志（同步 COM 调用，不开封面流）。
/// 先在局部构建新表最后一次性替换，计算期间共享列表始终保留上一份快照
fn refresh_list(m: &Manager, full: bool, gen: u64) -> bool {
    let Ok(v) = m.GetSessions() else { return false };
    let old = LIST.lock().unwrap().clone();
    let was = list_sig(&old);
    let mut next = Vec::with_capacity(v.Size().unwrap_or(0) as usize);
    for i in 0..v.Size().unwrap_or(0) {
        let Ok(s) = v.GetAt(i) else { continue };
        let app = s.SourceAppUserModelId().unwrap_or_default().to_string();
        let prev = old.get(i as usize).filter(|o| o.app == app);
        let info = s.GetPlaybackInfo().ok();
        let playing = info.as_ref().and_then(|i| i.PlaybackStatus().ok()) == Some(GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing);
        let skip = info.as_ref().and_then(|i| i.Controls().ok()).is_some_and(|c| c.IsPreviousEnabled().unwrap_or(false) || c.IsNextEnabled().unwrap_or(false));
        let cover = if full { has_cover(&s) } else { prev.map(|o| o.cover).unwrap_or_else(|| has_cover(&s)) };
        let exe = prev.map(|o| o.exe.clone()).unwrap_or_else(|| {
            if app.contains('\\') || app.to_lowercase().ends_with(".exe") { Some(app.clone()) } else { crate::tasks::aumid_exe(&app) }
        });
        next.push(Entry { s, app, exe, playing, cover, skip });
    }
    let now = list_sig(&next);
    let _g = GEN_LOCK.lock().unwrap();
    if GEN.load(Relaxed) != gen { return false; }
    *LIST.lock().unwrap() = next;
    was != now
}

fn work(tx: Sender<Msg>, rx: std::sync::mpsc::Receiver<Msg>, gen: u64) {
    unsafe { let _ = CoInitializeEx(None, COINIT_MULTITHREADED); }
    let Some(m) = Manager::RequestAsync().ok().and_then(|o| o.join().ok()) else { return };
    let t = tx.clone();
    let token = m.CurrentSessionChanged(&TypedEventHandler::new(move |_, _| { let _ = t.send(Msg::Session); Ok(()) })).unwrap_or(0);
    let t2 = tx.clone();
    let token_sessions = m.SessionsChanged(&TypedEventHandler::new(move |_, _| { let _ = t2.send(Msg::Session); Ok(()) })).unwrap_or(0);
    let mut watch: Option<Watch> = None;
    let mut watch_pos: Option<usize> = None;
    let mut list_watch: Vec<Watch> = Vec::new();
    let mut song = String::new();
    let installed = crate::ncm::installed();
    // 哪个应用的标题空着、从什么时候开始
    let mut blank: Option<(String, Instant)> = None;
    let mut msg = Msg::Session;
    #[allow(unused_assignments)]
    'work: loop {
        // 播放器常一次触发好几个事件，合并处理
        std::thread::sleep(Duration::from_millis(40));
        let (mut props, mut state, mut again, mut stop) = (false, false, false, false);
        let mut results = Vec::new();
        let mut poll = false;
        for n in std::iter::once(msg).chain(rx.try_iter()) {
            match n {
                Msg::Stop => { stop = true; break; }
                Msg::Session => (props, again) = (true, true),
                Msg::Props => props = true,
                Msg::State => state = true,
                Msg::Poll => poll = true,
                Msg::Lyric(k, v) => results.push((k, v)),
                Msg::Seek(k) => if let Some(w) = &watch { let d = get(|n| n.dur).unwrap_or(0.0); let _ = w.s.TryChangePlaybackPositionAsync((k * d * 1e7) as i64).and_then(|o| o.join()); },
            }
        }
        if stop || GEN.load(Relaxed) != gen { break; }
        if again {
            list_watch = m.GetSessions().ok().map(|v| (0..v.Size().unwrap_or(0)).filter_map(|i| v.GetAt(i).ok()).map(|s| Watch::new(s, &tx)).collect()).unwrap_or_default();
        }
        let poll_only = poll && !again && !props && !state;
        let lchg = !poll_only && refresh_list(&m, again || props, gen);
        // 属性或播放状态变化后重评最佳会话（封面状态读刚刷新的快照，不重开流）；只有真正换会话才清 song
        if again || props || state || (!poll_only && watch_pos.is_none()) {
            match pick_from_list(&m) {
                Some((idx, s)) if again || watch_pos != Some(idx) => {
                    watch = Some(Watch::new(s.clone(), &tx));
                    watch_pos = Some(idx);
                    { let _g = GEN_LOCK.lock().unwrap(); if GEN.load(Relaxed) == gen { *ACTIVE.lock().unwrap() = Some(s); } }
                    song.clear();
                    props = true;
                }
                None if watch.is_some() => {
                    watch = None;
                    watch_pos = None;
                    { let _g = GEN_LOCK.lock().unwrap(); if GEN.load(Relaxed) == gen { *ACTIVE.lock().unwrap() = None; } }
                    song.clear();
                    props = true;
                }
                _ => {}
            }
        }
        if GEN.load(Relaxed) != gen { break; }
        // 看得见的状态：很多播放器每秒上报一次进度，进度本来就按时间推算，没有别的变化就不必叫界面重画
        let face = || NOW.lock().unwrap().as_ref().map(|n| (n.title.clone(), n.artist.clone(), n.playing, (n.seek, n.video, n.controls), n.app.clone(), n.dur, n.rev, n.position()));
        let was = face();
        // 系统已有播放中的会话时不抢占。仅预览窗口需要媒体信息时也不读本地日志。
        let probe = installed && PLUG_ON.load(Relaxed) && !LIST.lock().unwrap().iter().any(|e| e.playing || crate::ncm::is(&e.app));
        let local = probe.then(crate::ncm::fallback).flatten();
        let was_local = get(Now::local_pid).flatten().is_some();
        let due = if let Some(local) = local {
            blank = None;
            update_local(local, &mut song, &tx, gen);
            None
        } else if !poll_only || was_local {
            if was_local { song.clear(); props = true; }
            update(watch.as_ref().map(|w| &w.s), props, &mut song, &mut blank, &tx, gen).map(|d| Instant::now() + d)
        } else { None };
        let now = face();
        // 切歌时多个查询可能在同一批次完成。不要让上一首的结果挤掉当前这首。
        let found = results.into_iter().rev().find(|(k, _)| *k == song);
        let same = !props && !again && found.is_none() && match (&was, &now) {
            (Some(a), Some(b)) => (&a.0, &a.1, a.2, a.3, &a.4, a.5, a.6) == (&b.0, &b.1, b.2, b.3, &b.4, b.5, b.6) && (a.7 - b.7).abs() < 0.5,
            (None, None) => true,
            _ => false,
        };
        if let Some((_, v)) = found {
            let _g = GEN_LOCK.lock().unwrap();
            if GEN.load(Relaxed) == gen {
                if let Some(n) = NOW.lock().unwrap().as_mut() {
                    (n.lyrics, n.words) = v;
                    n.lyrics_pending = false;
                }
            }
        }
        if !same || lchg { tell(); }
        msg = loop {
            // 网易云拖动进度时系统不会有任何通知，播放期间每秒看一眼它的日志有没有新记录
            let ncm = get(|n| n.playing && crate::ncm::is(&n.app)).unwrap_or(false);
            let rest = due.map(|d| d.saturating_duration_since(Instant::now())).or((probe || ncm).then_some(Duration::from_secs(1)));
            match if let Some(d) = rest { rx.recv_timeout(d) } else { rx.recv().map_err(|_| RecvTimeoutError::Disconnected) } {
                Ok(Msg::Stop) | Err(RecvTimeoutError::Disconnected) => break 'work,
                Ok(n) => break n,
                Err(RecvTimeoutError::Timeout) if due.is_some() => break Msg::Props,
                Err(RecvTimeoutError::Timeout) if probe => break Msg::Poll,
                Err(RecvTimeoutError::Timeout) => if crate::ncm::sync() { break Msg::State; },
            }
        };
    }
    drop(watch);
    drop(list_watch);
    { let _g = GEN_LOCK.lock().unwrap(); if GEN.load(Relaxed) == gen { *ACTIVE.lock().unwrap() = None; LIST.lock().unwrap().clear(); } }
    let _ = m.RemoveCurrentSessionChanged(token);
    let _ = m.RemoveSessionsChanged(token_sessions);
}

fn start_lyrics(n: &Now, key: &str, tx: &Sender<Msg>) -> bool {
    if n.title.is_empty() || !LYRICS.load(Relaxed) { return false; }
    let (p, a, t, d, k, tx) = (n.app.clone(), n.artist.clone(), n.title.clone(), n.dur, key.to_owned(), tx.clone());
    let ncm_id = n.local.as_ref().map(|local| local.1.clone());
    std::thread::Builder::new().stack_size(2 * 1024 * 1024).spawn(move || {
        let v = lyrics(&p, &a, &t, d, ncm_id.as_deref());
        let _ = tx.send(Msg::Lyric(k, v));
    }).is_ok()
}

fn update_local(local: crate::ncm::Local, song: &mut String, tx: &Sender<Msg>, gen: u64) {
    #[cfg(feature = "shot")]
    if FAKE.load(Relaxed) { return; }
    let crate::ncm::Local { pid, playing, song: s, title, artist, cover } = local;
    let key = format!("ncm:{}", s.id);
    let source = (pid, s.id, cover);
    let fresh = *song != key;
    let mut n = {
        let _g = GEN_LOCK.lock().unwrap();
        if GEN.load(Relaxed) != gen { return; }
        let mut now = NOW.lock().unwrap();
        // 正常播放不重复复制封面和歌词，也不唤醒界面。
        if let Some(n) = now.as_mut().filter(|n| !fresh && n.local.as_ref() == Some(&source)) {
            n.playing = playing;
            (n.title, n.artist, n.dur, n.pos, n.at) = (title, artist, s.dur, s.pos, Some(Instant::now()));
            return;
        }
        let mut n = Now { app: "cloudmusic.exe".into(), title, artist, playing, dur: s.dur, pos: s.pos, at: Some(Instant::now()), local: Some(source), ..Default::default() };
        if let Some(old) = now.as_ref() {
            n.rev = old.rev;
            if !fresh { n.lyrics = old.lyrics.clone(); n.words = old.words.clone(); n.lyrics_pending = old.lyrics_pending; }
        }
        n
    };
    n.cover = n.local.as_ref().and_then(|(_, _, f)| f.as_ref()).and_then(|f| crate::tasks::image_icon(f.to_str()?, 128));
    n.tone = n.cover.as_ref().map(|c| crate::wall::tone(&c.1)).unwrap_or(0);
    n.rev += 1;
    *song = key;
    if fresh { n.lyrics_pending = start_lyrics(&n, song, tx); }
    {
        let _g = GEN_LOCK.lock().unwrap();
        if GEN.load(Relaxed) != gen { return; }
        *NOW.lock().unwrap() = Some(n);
    }
}

/// 返回还要等多久再来看一次标题
fn update(s: Option<&Session>, props: bool, song: &mut String, blank: &mut Option<(String, Instant)>, tx: &Sender<Msg>, gen: u64) -> Option<Duration> {
    #[cfg(feature = "shot")]
    if FAKE.load(Relaxed) { return None; }
    let Some(s) = s else { *blank = None; let _g = GEN_LOCK.lock().unwrap(); if GEN.load(Relaxed) == gen { *NOW.lock().unwrap() = None; } return None };
    let app = s.SourceAppUserModelId().map(|s| s.to_string()).unwrap_or_default();
    let mut n = NOW.lock().unwrap().clone().unwrap_or_default();
    // 换了播放器就从头来：新的可能什么都不报，不能留着上一个的歌名和封面
    if n.app != app || n.local.is_some() { n = Now { rev: n.rev + 1, app, ..Default::default() }; }
    // 按上一次的状态推算到此刻的进度：播放器没有新的上报时接着用它
    let (here, mut moved) = (n.position(), false);
    let was_playing = n.playing;
    let info = s.GetPlaybackInfo();
    n.playing = info.as_ref().ok().and_then(|i| i.PlaybackStatus().ok()) == Some(GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing);
    n.video = info.as_ref().ok().and_then(|i| i.PlaybackType().ok()).and_then(|t| t.Value().ok()) == Some(windows::Media::MediaPlaybackType::Video);
    let controls = info.and_then(|i| i.Controls()).ok();
    n.controls = controls.as_ref().map(|c| [
        c.IsPreviousEnabled().unwrap_or(false),
        c.IsPlayPauseToggleEnabled().unwrap_or(false) || if n.playing { c.IsPauseEnabled() } else { c.IsPlayEnabled() }.unwrap_or(false),
        c.IsNextEnabled().unwrap_or(false),
    ]);
    n.seek = controls.is_some_and(|c| c.IsPlaybackPositionEnabled().unwrap_or(false));
    if let Ok(t) = s.GetTimelineProperties() {
        let sec = |d: windows::core::Result<windows::Foundation::TimeSpan>| d.map(|d| d.Duration as f64 / 1e7).unwrap_or(0.0);
        n.dur = sec(t.EndTime());
        let raw = (t.Position().map(|d| d.Duration).unwrap_or(0), t.LastUpdatedTime().map(|u| u.UniversalTime).unwrap_or(0));
        moved = raw != n.raw && !n.old.is_some_and(|(p, at)| at.elapsed() < Duration::from_secs(3) && (raw.0 as f64 / 1e7 - p).abs() < 3.0);
        n.raw = raw;
        if moved {
            n.pos = raw.0 as f64 / 1e7;
            // 播放器上报位置的时刻可能早于现在，补上差值
            let late = (now_filetime() - raw.1) as f64 / 1e7;
            if n.playing && (0.0..3600.0).contains(&late) { n.pos += late; }
            if n.playing && was_playing && player_id(&n.app) == "applemusic" {
                n.pos = players::smooth_seconds(here, n.pos, raw.0);
            }
        } else {
            // 只是暂停、继续或换了歌名：上报的位置还是旧的，照它算会把暂停的那段时间也加进去
            n.pos = here;
        }
    } else {
        // 部分播放器不提供时间轴，暂停时也要停住根据播放状态推算的进度。
        n.pos = here;
    }
    n.at = Some(Instant::now());
    if props {
        if let Some(p) = s.TryGetMediaPropertiesAsync().ok().and_then(|o| o.join().ok()) {
            n.title = p.Title().unwrap_or_default().to_string().trim().to_owned();
            let mut artist = p.Artist().unwrap_or_default().to_string();
            if artist.trim().is_empty() { artist = p.AlbumArtist().unwrap_or_default().to_string(); }
            n.artist = players::artist(&n.app, &artist, &p.AlbumTitle().unwrap_or_default().to_string()).to_owned();
            if !n.title.is_empty() { n.plain = false; }
            let key = format!("{}\n{}\n{}", n.app, n.artist, n.title);
            let fresh = key != *song;
            if fresh { n.lyrics.clear(); n.words = Default::default(); }
            // 换歌了而播放器还没报新歌的位置（网易云从来不报）：从头算
            if fresh && !song.is_empty() {
                n.old = (here > 3.0).then(|| (here, Instant::now()));
                if !moved || n.old.is_some() && (n.pos - here).abs() < 3.0 { n.pos = 0.0; }
            }
            // 播放器（如网易云）切歌时会分两次触发 MediaPropertiesChanged：先改歌名、稍后再换封面；
            // 每次属性变化都核对缩略图字节哈希，变了才解码更新，没变不重复解码
            match p.Thumbnail().ok().and_then(|t| cover_bytes(&t)) {
                Some(b) => {
                    let h = hash_bytes(&b);
                    if n.cover.is_none() || h != n.cover_hash {
                        let c = crate::tasks::image_bytes(&b, 128);
                        if fresh || c.is_some() {
                            n.tone = c.as_ref().map(|c| crate::wall::tone(&c.1)).unwrap_or(0);
                            n.cover = c;
                            n.cover_hash = if n.cover.is_some() { h } else { 0 };
                            n.rev += 1;
                        }
                    }
                }
                None if fresh => {
                    n.tone = 0;
                    n.cover = None;
                    n.cover_hash = 0;
                    n.rev += 1;
                }
                None => {}
            }
            if fresh {
                *song = key;
                n.lyrics_pending = start_lyrics(&n, song, tx);
            }
        }
    }
    // 网易云不报进度和时长，从它的日志里算
    if crate::ncm::is(&n.app) {
        if let Some(s) = crate::ncm::now(&n.title) { (n.dur, n.pos, n.at) = (s.dur, s.pos, Some(Instant::now())); }
    }
    n.seek &= n.dur > 0.;
    // 直播一类的应用只报「正在播放」，不报标题：拿应用名和图标顶上。放在查歌词之后，应用名不会拿去搜
    let mut wait = None;
    if n.title.is_empty() {
        if blank.as_ref().is_none_or(|b| b.0 != n.app) { *blank = Some((n.app.clone(), Instant::now())); }
        match stand(n.playing, n.plain, blank.as_ref().map_or(Duration::ZERO, |b| b.1.elapsed())) {
            Stand::Show => {
                n.title = label(&n.app);
                if !std::mem::replace(&mut n.plain, true) && n.cover.is_none() {
                    n.cover = crate::tasks::shell_icon(&target_of(&n.app), 128);
                    n.rev += 1;
                }
            }
            Stand::Wait(d) => wait = Some(d),
            Stand::Hide => {}
        }
    } else if !n.plain { *blank = None; }
    { let _g = GEN_LOCK.lock().unwrap(); if GEN.load(Relaxed) == gen { *NOW.lock().unwrap() = (!n.title.is_empty()).then_some(n); } }
    wait
}

fn now_filetime() -> i64 {
    let f = unsafe { windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime() };
    (f.dwHighDateTime as i64) << 32 | f.dwLowDateTime as i64
}

fn cover_bytes(r: &windows::Storage::Streams::IRandomAccessStreamReference) -> Option<Vec<u8>> {
    use windows::Storage::Streams::*;
    let s = r.OpenReadAsync().ok()?.join().ok()?;
    let n = s.Size().ok()?;
    if n == 0 || n > 8 << 20 { return None; }
    let d = DataReader::CreateDataReader(&s.GetInputStreamAt(0).ok()?).ok()?;
    d.LoadAsync(n as u32).ok()?.join().ok()?;
    let mut b = vec![0u8; n as usize];
    d.ReadBytes(&mut b).ok()?;
    Some(b)
}

fn hash_bytes(b: &[u8]) -> u64 {
    let mut h = 0xcbf29ce484222325u64;
    for &x in b {
        h ^= x as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

// ---------- 歌词 ----------

fn dir() -> PathBuf { crate::config::dir().join("lyrics") }
/// 联网取到的歌词单独放，可以随时清；lyrics 里可能有主人自己放的，以前下载的也分不出来，都不动
fn kept() -> PathBuf { crate::config::dir().join("lyrics-cache") }
/// 一首几 KB，够放几千首
const KEPT: u64 = 8 << 20;
fn cached(kept: &std::path::Path, file: &str) -> Option<String> {
    let f = kept.join(file);
    let s = std::fs::read_to_string(&f).ok()?;
    crate::store::touch(&f);
    Some(s)
}

fn text(url: &str) -> Option<String> { crate::net::text(url, 4 << 20, 8, &[("Referer", "https://y.qq.com/")]) }
/// 比较歌名用：去掉空格和括号里的说明，不分大小写
fn plain(s: &str) -> String {
    let mut deep = 0;
    s.to_lowercase().chars().filter(|c| { match c { '(' | '（' | '[' | '【' => deep += 1, ')' | '）' | ']' | '】' => { deep -= 1; return false; } _ => {} } deep <= 0 && !c.is_whitespace() }).collect()
}
/// 搜索结果里最像的一首：歌名、歌手要对得上，时长越接近越好（同名的现场版、翻唱很多）
fn best(s: &str, artist: &str, title: &str, dur: f64) -> Option<String> {
    let (a, t) = (plain(artist), plain(title));
    s.split("\"albumid\":").skip(1).filter_map(|x| {
        let (mid, name) = (json_str(x, "songmid")?, json_str(x, "songname")?);
        let sec: f64 = x.split("\"interval\":").nth(1)?.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()?;
        let who = x.split("\"singer\":").nth(1).unwrap_or("").split(']').next().unwrap_or("").split("\"name\":").skip(1).filter_map(|n| json_str(&format!("\"n\":{n}"), "n")).map(|n| plain(&n)).any(|n| !n.is_empty() && (a.contains(&n) || n.contains(&a)));
        let same = plain(&name) == t;
        if !who || !same && !plain(&name).contains(&t) && !t.contains(&plain(&name)) { return None; }
        let off = if dur > 0.0 { (sec - dur).abs() } else { 0.0 };
        Some((mid, off + if same { 0.0 } else { 20.0 } + if name.to_lowercase() == title.to_lowercase() { 0.0 } else { 2.0 }))
    }).min_by(|a, b| a.1.total_cmp(&b.1)).filter(|b| b.1 < 40.0).map(|b| b.0)
}
/// QQ 音乐的公开歌词，中文歌最全
fn from_qq(artist: &str, title: &str, dur: f64) -> Option<String> {
    let s = text(&format!("https://c.y.qq.com/soso/fcgi-bin/client_search_cp?format=json&n=8&p=1&cr=1&w={}", enc(&format!("{title} {artist}"))))?;
    let mid = best(&s, artist, title, dur)?;
    let l = json_str(&text(&format!("https://c.y.qq.com/lyric/fcgi-bin/fcg_query_lyric_new.fcg?songmid={}&format=json&nobase64=1", enc(&mid)))?, "lyric")?;
    let l = crate::qrc::unxml(&l);
    (parse_lrc(&l).len() > 2).then_some(l)
}

/// 酷狗的公开歌词：同一首歌的各个版本都带时长，挑时长对得上的
fn from_kugou(artist: &str, title: &str, dur: f64) -> Option<String> {
    let s = text(&format!("https://krcs.kugou.com/search?ver=1&man=yes&client=mobi&keyword={}", enc(&format!("{title} {artist}"))))?;
    let (id, key) = kugou_best(&s, artist, title, dur)?;
    let b = json_str(&text(&format!("https://lyrics.kugou.com/download?ver=1&client=pc&id={}&accesskey={}&fmt=lrc&charset=utf8", enc(&id), enc(&key)))?, "content")?;
    let l = String::from_utf8(unbase64(&b)?).ok()?;
    (parse_lrc(&l).len() > 2).then_some(l)
}
/// 候选里歌名、歌手对得上且时长相差不到 3 秒的那份：(编号, 取歌词用的口令)
fn kugou_best(s: &str, artist: &str, title: &str, dur: f64) -> Option<(String, String)> {
    let (a, t) = (plain(artist), plain(title));
    s.split("{\"id\":\"").skip(1).filter_map(|x| {
        let (who, name) = (plain(&json_str(x, "singer")?), plain(&json_str(x, "song")?));
        if who.is_empty() || name.is_empty() || !a.contains(&who) && !who.contains(&a) || !t.contains(&name) && !name.contains(&t) { return None; }
        let ms: f64 = x.split("\"duration\":").nth(1)?.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()?;
        let off = if dur > 0.0 { (ms / 1000.0 - dur).abs() } else { 0.0 };
        (off < 3.0).then(|| Some((x.split('"').next()?.to_string(), json_str(x, "accesskey")?, off + if name == t { 0.0 } else { 1.0 }))).flatten()
    }).min_by(|a, b| a.2.total_cmp(&b.2)).map(|b| (b.0, b.1))
}
fn unbase64(s: &str) -> Option<Vec<u8>> {
    let (mut out, mut acc, mut n) = (vec![], 0u32, 0);
    for c in s.bytes() {
        let v = match c { b'A'..=b'Z' => c - b'A', b'a'..=b'z' => c - b'a' + 26, b'0'..=b'9' => c - b'0' + 52, b'+' => 62, b'/' => 63, b'=' | b'\r' | b'\n' => continue, _ => return None };
        acc = acc << 6 | v as u32;
        n += 6;
        if n >= 8 { n -= 8; out.push((acc >> n) as u8); }
    }
    Some(out)
}

/// 开头的「歌名 - 歌手」和「词：」「曲：」「编曲：」这些制作信息不是歌词；去掉后前奏时显示的是歌名
fn tidy(mut v: Vec<(f64, String)>, title: &str) -> Vec<(f64, String)> {
    let t = crate::qrc::norm(title);
    let credit = |s: &str| s.split_once([':', '：']).is_some_and(|(k, _)| (1..=12).contains(&k.trim().chars().count()));
    let head = v.iter().take_while(|l| l.1.is_empty() || credit(&l.1) || !t.is_empty() && l.1.contains(" - ") && crate::qrc::norm(&l.1).contains(&t)).count();
    if head < v.len() { v.drain(..head); }
    v
}

fn lyrics(app: &str, artist: &str, title: &str, dur: f64, ncm_id: Option<&str>) -> timed::Sheet {
    let player = player_id(app);
    if let Some(sheet) = sources::local(&dir(), &player, artist, title) { return sheet; }
    if player == "sodamusic" {
        if let Some(sheet) = soda::lookup(artist, title, dur) { return sheet; }
    }
    if let Some(sheet) = sources::native(&player, artist, title, dur, ncm_id) {
        if !sheet.1.is_empty() { return sheet; }
        return (tidy(sheet.0, title), Default::default());
    }
    let lines = players::own_lrc(&dir(), artist, title).unwrap_or_else(|| fallback(artist, title, dur));
    (tidy(lines, title), Default::default())
}

fn fallback(artist: &str, title: &str, dur: f64) -> Vec<(f64, String)> {
    let f = players::lrc_name(&format!("{artist} - {title}"));
    if let Some(s) = cached(&kept(), &f) { return parse_lrc(&s); }
    if !ONLINE.load(Relaxed) || artist.is_empty() { return vec![]; }
    // 参数全部百分号编码，歌名里的引号等字符不会改变 URL 结构
    let l = from_qq(artist, title, dur).or_else(|| from_kugou(artist, title, dur)).or_else(|| json_str(&text(&format!("https://lrclib.net/api/get?artist_name={}&track_name={}", enc(artist), enc(title)))?, "syncedLyrics"));
    let Some(l) = l else { return vec![] };
    let _ = crate::dist::write(&kept().join(f), l.as_bytes());
    crate::store::thin(&kept(), KEPT, |n| n.ends_with(".lrc"));
    parse_lrc(&l)
}

pub fn enc(s: &str) -> String { s.bytes().map(|b| if b.is_ascii_alphanumeric() { (b as char).to_string() } else { format!("%{b:02X}") }).collect() }

/// 从 JSON 中取一个字符串字段
pub fn json_str(s: &str, key: &str) -> Option<String> {
    let k = format!("\"{key}\":");
    let mut c = s[s.find(&k)? + k.len()..].trim_start().strip_prefix('"')?.chars();
    let mut u: Vec<u16> = vec![];
    let mut b = [0; 2];
    loop {
        match c.next()? {
            '"' => return Some(String::from_utf16_lossy(&u)),
            '\\' => match c.next()? {
                'n' => u.push(10),
                'r' | 't' | 'b' | 'f' => u.push(32),
                'u' => { let h: String = c.by_ref().take(4).collect(); u.push(u16::from_str_radix(&h, 16).ok()?); }
                x => u.extend_from_slice(x.encode_utf16(&mut b)),
            },
            x => u.extend_from_slice(x.encode_utf16(&mut b)),
        }
    }
}

pub fn parse_lrc(s: &str) -> Vec<(f64, String)> {
    let mut v = vec![];
    let mut offset = 0.;
    for l in s.trim_start_matches('\u{feff}').lines() {
        let (mut r, mut at) = (l.trim(), vec![]);
        if let Some(ms) = r.strip_prefix("[offset:").and_then(|x| x.strip_suffix(']')).and_then(|x| x.trim().parse::<i32>().ok()) {
            offset = ms as f64 / 1000.;
            continue;
        }
        while let Some((t, rest)) = r.strip_prefix('[').and_then(|x| x.split_once(']')) {
            let Some(x) = t.split_once(':').and_then(|(m, s)| Some(m.parse::<u32>().ok()? as f64 * 60.0 + s.replace(':', ".").parse::<f64>().ok()?)) else { break };
            if x.is_finite() { at.push(x); }
            r = rest.trim();
        }
        for t in at { v.push((t, r.to_string())); }
    }
    for (t, _) in &mut v { *t -= offset; }
    v.sort_by(|a, b| a.0.total_cmp(&b.0));
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn playing_beats_stale_current_and_cover() {
        assert!(priority(true, false, false, false) > priority(false, true, true, true));
        assert!(priority(true, true, false, false) > priority(true, false, true, true));
        assert!(priority(false, true, false, false) > priority(false, false, true, true));
    }
    #[test]
    fn own_lyrics_first() {
        let d = std::env::temp_dir().join(format!("deskglaze-lrc-{}", std::process::id()));
        let (own, kept) = (d.join("lyrics"), d.join("lyrics-cache"));
        for p in [&own, &kept] { std::fs::create_dir_all(p).unwrap(); }
        assert!(players::own_lrc(&own, "A", "B").is_none());
        std::fs::write(kept.join("A - B.lrc"), "缓存").unwrap();
        assert_eq!(cached(&kept, "A - B.lrc").as_deref(), Some("缓存"));
        std::fs::write(own.join("B - A.lrc"), "\u{feff}[00:02.00]test-2\n[offset:+500]").unwrap();
        assert_eq!(players::own_lrc(&own, "A", "B").unwrap()[0].0, 1.5);
        std::fs::write(own.join("A - B.lrc"), "[00:01.00]test-1").unwrap();
        assert_eq!(players::own_lrc(&own, "A", "B").unwrap()[0].0, 1.);
        std::fs::remove_dir_all(d).unwrap();
    }
    #[test]
    fn lrc() {
        let v = parse_lrc("[ar:x]\n[00:01.50]一\n[00:10.00][01:00.0]二\n[00:05]\n乱七八糟");
        assert_eq!(v.iter().map(|x| (x.0, x.1.as_str())).collect::<Vec<_>>(), [(1.5, "一"), (5.0, ""), (10.0, "二"), (60.0, "二")]);
        let n = Now { lyrics: v, pos: 7.0, ..Default::default() };
        assert_eq!(n.lyric().0, None);
        let n = Now { pos: 12.0, ..n };
        assert_eq!(n.lyric().0, Some("二"));
        assert!((n.lyric().1.unwrap() - 47.85).abs() < 0.01);
    }
    #[test]
    fn no_title() {
        let ms = Duration::from_millis;
        // 刚空下来先等；一直空着就顶上；顶上以后暂停也留着；没在播放的不管
        assert_eq!(stand(true, false, ms(0)), Stand::Wait(BLANK));
        assert_eq!(stand(true, false, ms(1000)), Stand::Wait(ms(500)));
        assert_eq!(stand(true, false, BLANK), Stand::Show);
        assert_eq!(stand(false, true, ms(0)), Stand::Show);
        assert_eq!(stand(false, false, ms(9000)), Stand::Hide);
        assert_eq!(bare("5421.App_x1y2z3!App"), "5421.App");
        assert_eq!(bare("C:\\a b\\player.exe"), "player");
        assert_eq!(bare("Helium"), "Helium");
    }
    /// 商店应用的名字和图标取不取得到：LABEL_APP=应用标识 cargo test named -- --ignored --nocapture
    #[test]
    #[ignore]
    fn named() {
        unsafe { let _ = CoInitializeEx(None, COINIT_MULTITHREADED); }
        for a in std::env::var("LABEL_APP").unwrap_or_default().split(';') { println!("{a} => {} 图标 {:?}", label(a), crate::tasks::shell_icon(&target_of(a), 128).map(|p| p.0)); }
    }
    /// 实机验证：关闭网易云系统媒体控制并播放有封面的歌曲，其他播放器暂停。
    #[test]
    #[ignore]
    fn live_ncm_local() {
        want(true, false, false, HWND::default());
        let snapshot = || get(|n| (n.local.is_some(), n.name(), n.playing, n.cover.is_some(), n.position(), n.dur, n.rev));
        for _ in 0..50 {
            if get(Now::local_pid).flatten().is_some() { break; }
            std::thread::sleep(Duration::from_millis(100));
        }
        let a = snapshot().expect("没有读取到音乐");
        std::thread::sleep(Duration::from_millis(2300));
        let b = snapshot().unwrap();
        want(false, false, false, HWND::default());
        println!("{a:?} -> {b:?}");
        assert!(a.0 && a.2 && a.3 && a.4 < a.5);
        assert!(b.0 && b.4 > a.4 && b.6 == a.6);
    }
    /// 实机看一遍真实播放器（先让它放歌）：cargo test live -- --ignored --nocapture
    #[test]
    #[ignore]
    fn live() {
        want(true, true, true, HWND::default());
        for _ in 0..std::env::var("LIVE_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(20) * 2 {
            std::thread::sleep(Duration::from_millis(500));
            let f = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
            println!("{:02}:{:02}:{:02}.{:03} {:?}", f.wHour, f.wMinute, f.wSecond, f.wMilliseconds, get(|n| (n.app.clone(), n.name(), n.playing, format!("{:.1}/{:.1}", n.position(), n.dur), n.lines().0.len(), n.lyric().0.map(String::from))));
        }
    }
    /// 联网的几个歌词来源各取一次：cargo test sources -- --ignored --nocapture
    #[test]
    #[ignore]
    fn sources() {
        let n = |l: Option<String>| l.map(|l| { let v = tidy(parse_lrc(&l), "一生有你 (DJ小鱼儿版)"); (v.len(), v.first().cloned()) });
        println!("酷狗 {:?}", n(from_kugou("王小乱", "一生有你 (DJ小鱼儿版)", 243.85)));
        println!("酷狗（时长对不上） {:?}", n(from_kugou("王小乱", "一生有你 (DJ小鱼儿版)", 300.0)));
        println!("QQ {:?}", n(from_qq("王小乱", "一生有你 (DJ小鱼儿版)", 243.85)));
        println!("网易云时间行数 {:?}", sources::fetch_ncm("316100").map(|v| v.0.len()));
    }
    #[test]
    fn kugou() {
        let c = |id: &str, who: &str, name: &str, ms: u32| format!(r#"{{"id":"{id}","product_from":"x","accesskey":"K{id}","can_score":false,"singer":"{who}","song":"{name}","duration":{ms},"uid":"1"}}"#);
        let s = format!(r#"{{"status":200,"candidates":[{}]}}"#, [c("1", "王小乱", "一生有你", 18860), c("2", "别人", "一生有你", 243000), c("3", "王小乱", "一生有你", 243000), c("4", "王小乱", "一生有你", 182000)].join(","));
        assert_eq!(kugou_best(&s, "王小乱", "一生有你 (DJ小鱼儿版)", 243.85), Some(("3".into(), "K3".into())));
        assert_eq!(kugou_best(&s, "王小乱", "一生有你", 0.0), Some(("1".into(), "K1".into())));
        assert_eq!(kugou_best(&s, "王小乱", "一生有你", 300.0), None);
        assert_eq!(unbase64("W3RpOuS4gF0NCg==").unwrap(), "[ti:一]\r\n".as_bytes());
        assert_eq!(unbase64("a b"), None);
    }
    #[test]
    fn credits() {
        let l = |v: &[(f64, &str)]| v.iter().map(|x| (x.0, x.1.to_string())).collect::<Vec<_>>();
        // QQ 音乐、酷狗、网易云各自的开头
        assert_eq!(tidy(l(&[(0.0, "一生有你 (DJ小鱼儿版) - 王小乱"), (0.6, "词：卢庚戌"), (1.9, "编曲：DJ小鱼儿"), (3.8, "多少人曾爱慕你"), (7.5, "他说：再见")]), "一生有你 (DJ小鱼儿版)"), l(&[(3.8, "多少人曾爱慕你"), (7.5, "他说：再见")]));
        assert_eq!(tidy(l(&[(0.0, "王小乱 - 一生有你"), (0.7, "作词 : Wonderful"), (1.0, "Lyrics by：Dan Balan"), (2.0, ""), (3.0, "窗外的天气")]), "一生有你"), l(&[(3.0, "窗外的天气")]));
        // 全是制作信息或只有一句提示时原样留着
        assert_eq!(tidy(l(&[(0.0, "作曲：甲")]), "x").len(), 1);
        assert_eq!(tidy(l(&[(0.0, "此歌曲为没有填词的纯音乐，请您欣赏")]), "x").len(), 1);
    }
    #[test]
    fn choose() {
        // 取自真实的搜索结果格式
        let song = |mid: &str, name: &str, sec: u32, who: &str| format!(r#"{{"albumid":1,"albumname":"x","interval":{sec},"singer":[{{"id":1,"mid":"m","name":"{who}","name_hilight":"y"}}],"songid":2,"songmid":"{mid}","songname":"{name}","songname_hilight":"z"}}"#);
        let s = format!("[{}]", [song("live", "三国恋 (Live)", 157, "Tank吕建忠"), song("ok", "三国恋", 246, "Tank吕建忠"), song("cover", "三国恋", 246, "别人")].join(","));
        assert_eq!(best(&s, "Tank吕建忠", "三国恋", 246.2).as_deref(), Some("ok"));
        assert_eq!(best(&s, "Tank吕建忠", "三国恋", 157.0).as_deref(), Some("live"));
        assert_eq!(best(&s, "周杰伦", "三国恋", 246.0), None);
        assert_eq!(best(&s, "Tank吕建忠", "晴天", 246.0), None);
        assert_eq!(plain("晴天 (Live版) "), "晴天");
    }
    #[test]
    fn json() {
        let s = r#"{"id":1,"plainLyrics":null,"syncedLyrics":"[00:01.00] \"a\"\n[00:02.00] \u4f60\ud83d\ude00"}"#;
        assert_eq!(json_str(s, "syncedLyrics").unwrap(), "[00:01.00] \"a\"\n[00:02.00] 你😀");
        assert_eq!(json_str(s, "plainLyrics"), None);
        assert_eq!(json_str(r#"{"a":"断"#, "a"), None);
        assert_eq!(enc("a\"&你"), "a%22%26%E4%BD%A0");
    }
}
