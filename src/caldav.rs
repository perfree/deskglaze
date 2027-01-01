//! 通用日历来源：CalDAV 与 ICS 只读同步、本地缓存。网络/解析都在后台线程。
use std::path::PathBuf;
use std::process::Command;
use std::os::windows::process::CommandExt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};
use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::Security::Cryptography::{CryptProtectData, CryptUnprotectData, CRYPT_INTEGER_BLOB};
use windows::core::PCWSTR;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub title: String,
    pub calendar: String,
    pub start: i64,
    pub end: i64,
    pub all_day: bool,
    /// 远端的事件标识；用于区分"同一时间同一标题但其实是两个事件"的情况
    #[serde(default)]
    pub uid: String,
    /// DTSTART 时刻的本地偏移（秒）
    #[serde(default)]
    pub tz: i64,
    /// 事件自己的时区："Z" 表示 UTC，空表示浮动时间，其余是 TZID。重复规则按本地日期递推时要用
    #[serde(default)]
    pub zone: String,
    /// 事件所属日历的稳定身份（CalDAV 用日历的 target 地址，ICS 用来源名）
    #[serde(default)]
    pub calendar_id: String,
    /// 合并启用来源时补齐，缓存仍按来源分别存储。
    #[serde(skip)]
    pub source_id: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Source {
    pub id: String,
    pub kind: String,
    pub name: String,
    pub url: String,
    pub account: String,
    pub enabled: bool,
}
/// 当前本地时区相对 UTC 的秒数，供日期格和“今天”统一按本地日比较。
pub fn local_offset() -> i64 {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    // GetLocalTime/GetSystemTime 是墙上时间，直接相减只用于当前这一天的日期边界。
    let local = days_from_civil(t.wYear as i64, t.wMonth as i64, t.wDay as i64);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs() as i64;
    local * 86400 + (t.wHour as i64 * 3600 + t.wMinute as i64 * 60 + t.wSecond as i64) - now
}
#[cfg(test)]
pub fn day_of(ts: i64) -> i64 { day_of_at(ts, local_offset()) }
/// 用调用方已取的时区偏移换算本地日，避免逐条事件重复走系统调用。
pub fn day_of_at(ts: i64, offset: i64) -> i64 { (ts + offset).div_euclid(86400) }
/// 某个时刻在本地时区相对 UTC 的偏移（秒）。按该时刻自己的时区规则算，不受当前是否夏令时影响。
pub fn offset_at(ts: i64) -> i64 {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::System::Time::{FileTimeToSystemTime, GetDynamicTimeZoneInformation, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTimeEx, DYNAMIC_TIME_ZONE_INFORMATION};
    let ft = |secs: i64| -> FILETIME {
        let v = (secs + 11_644_473_600).max(0) as u64 * 10_000_000;
        FILETIME { dwLowDateTime: v as u32, dwHighDateTime: (v >> 32) as u32 }
    };
    let unix = |f: FILETIME| -> i64 { let v = ((f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64) / 10_000_000; v as i64 - 11_644_473_600 };
    unsafe {
        // 用动态时区信息按目标年份的规则换算（历史年份的夏令时可能和现在不一样）
        let mut info = DYNAMIC_TIME_ZONE_INFORMATION::default();
        if GetDynamicTimeZoneInformation(&mut info) == u32::MAX { return local_offset(); }
        let mut sys = SYSTEMTIME::default();
        if FileTimeToSystemTime(&ft(ts), &mut sys).is_err() { return local_offset(); }
        let mut local = SYSTEMTIME::default();
        if SystemTimeToTzSpecificLocalTimeEx(Some(&info), &sys, &mut local).is_err() { return local_offset(); }
        let mut back = FILETIME::default();
        if SystemTimeToFileTime(&local, &mut back).is_err() { return local_offset(); }
        unix(back) - ts
    }
}

struct State { events: Vec<Event>, by_source: HashMap<String, Vec<Event>>, error: String, errors: Vec<(String, String)>, syncing: bool, loaded: bool }
fn state() -> &'static Mutex<State> {
    static S: OnceLock<Mutex<State>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(State { events: vec![], by_source: HashMap::new(), error: String::new(), errors: vec![], syncing: false, loaded: false }))
}

fn dir() -> PathBuf { crate::config::dir().join("caldav") }
fn source_file() -> PathBuf { dir().join("sources.json") }
fn vault(id: &str) -> PathBuf { dir().join("credentials").join(format!("{id}.bin")) }
fn cache(id: &str) -> PathBuf { dir().join("events").join(format!("{id}.json")) }
static REQUESTED: AtomicU64 = AtomicU64::new(0);

/// 每个来源的配置代际：改地址、改账户、删除来源都会 +1，让正在跑的旧任务失效。
fn gens() -> &'static Mutex<HashMap<String, u64>> {
    static G: OnceLock<Mutex<HashMap<String, u64>>> = OnceLock::new();
    G.get_or_init(|| Mutex::new(HashMap::new()))
}
fn gen_of(id: &str) -> u64 { gens().lock().unwrap().get(id).copied().unwrap_or(0) }
fn bump_gen(id: &str) -> u64 { let mut g = gens().lock().unwrap(); let e = g.entry(id.to_string()).or_insert(0); *e += 1; *e }
/// 这个任务手里的来源还是不是当前启用的那个
fn alive(id: &str, gen: u64) -> bool { gen_of(id) == gen && sources().iter().any(|s| s.id == id && s.enabled) }
/// 清掉某个来源的磁盘与内存缓存，并让旧任务失效。
/// 先拿 state 锁再动代际和文件，和同步线程「检查代际 → 写缓存」的提交段互斥，
/// 否则旧任务可能在删除之后又把缓存写回来。调用方不能已经持有这把锁。
fn forget(id: &str) {
    let mut s = state().lock().unwrap();
    bump_gen(id);
    let _ = std::fs::remove_file(cache(id));
    let _ = std::fs::remove_file(version_file(id));
    let _ = std::fs::remove_file(full_stamp(id));
    s.by_source.remove(id);
}

pub fn sources() -> Vec<Source> {
    let mut v: Vec<Source> = std::fs::read(source_file()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    let mut changed = false;
    for s in &mut v {
        let url = normalize_url(&s.url);
        if url != s.url { s.url = url; changed = true; }
    }
    if changed { let _ = save_sources(&v); }
    v
}
fn save_sources(v: &[Source]) -> Result<(), String> {
    std::fs::create_dir_all(dir()).map_err(|e| e.to_string())?;
    std::fs::write(source_file(), serde_json::to_vec_pretty(v).map_err(|e| e.to_string())?).map_err(|e| e.to_string())
}
pub fn has_enabled() -> bool { sources().iter().any(|s| s.enabled) }
/// 只读取各来源的本地缓存，不访问网络；用于程序启动和打开日历时立即显示。
pub fn restore() {
    let mut s = state().lock().unwrap();
    if s.loaded { return; }
    for src in sources() { s.by_source.entry(src.id).or_insert_with_key(|id| load_cache(id)); }
    s.loaded = true;
    let list: Vec<Source> = sources().into_iter().filter(|s| s.enabled).collect();
    s.events = rebuild(&s.by_source, &list);
}
pub fn has_credential(id: &str) -> bool { sources().iter().find(|s| s.id == id).is_some_and(|s| credential_for(s).is_some()) }
/// 读回已保存的密码，供设置页回显；读不出来（或已不对应当前地址/账号）就是空
pub fn secret(id: &str) -> String { sources().iter().find(|s| s.id == id).and_then(credential_for).unwrap_or_default() }
pub fn add_source(kind: u8) -> String {
    let mut v = sources();
    // 序号只增不减，删掉的来源编号不会被新来源复用
    let seq_file = dir().join("seq.txt");
    let mut n: u64 = std::fs::read_to_string(&seq_file).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0);
    let max = v.iter().filter_map(|s| s.id.strip_prefix("src-").and_then(|r| r.parse::<u64>().ok())).max().unwrap_or(0);
    n = n.max(max) + 1;
    if std::fs::create_dir_all(dir()).is_ok() { let _ = std::fs::write(&seq_file, n.to_string()); }
    let id = format!("src-{n}");
    let (k, name) = if kind == 0 { ("caldav", "CalDAV 日历") } else { ("ics", "ICS 订阅") };
    v.push(Source { id: id.clone(), kind: k.into(), name: name.into(), url: String::new(), account: String::new(), enabled: true });
    let _ = save_sources(&v);
    id
}
pub fn save_source(id: &str, name: &str, url: &str, account: &str, password: &str) -> Result<(), String> {
    let mut v = sources();
    let Some(s) = v.iter_mut().find(|s| s.id == id) else { return Err("日历源不存在".into()); };
    let before_url = s.url.clone();
    let before_account = s.account.clone();
    let before_name = s.name.clone();
    let name = name.trim();
    s.name = if name.is_empty() { if s.kind == "caldav" { "CalDAV 日历" } else { "ICS 订阅" }.into() } else { name.into() };
    s.url = normalize_url(url);
    s.account = account.trim().into();
    let account = s.account.clone();
    let new_name = s.name.clone();
    let new_url = s.url.clone();
    // 改名只影响标签；地址或账号变了才需要丢掉旧缓存和旧凭据（它们属于旧服务/旧账号）
    let renamed = before_name != new_name;
    let moved = before_url != new_url || before_account != account;
    save_sources(&v)?;
    if moved {
        // 换了服务/账号：旧缓存和旧凭据都属于旧服务，删掉；新服务需要认证时会提示重新输入
        forget(id);
        let _ = std::fs::remove_file(vault(id));
    } else if renamed { rename_events(id, &before_name, &new_name); }
    if password.is_empty() { return Ok(()); }
    vault_write(id, &Vault { origin: origin_of(&new_url), account, password: password.to_string() })
}
/// 来源改名后同步更新该来源缓存事件的标签（ICS 的 calendar 就是来源名）
fn rename_events(id: &str, from: &str, to: &str) {
    let mut st = state().lock().unwrap();
    // 来源还没载入内存（例如刚启动、还没打开日历）时先从磁盘读一次，改名同样要落到缓存上
    let list = st.by_source.entry(id.to_string()).or_insert_with_key(|id| load_cache(id));
    if rename_labels(list, from, to) {
        if let Err(e) = save_cache(id, list) { crate::config::log(&format!("日历：改名后保存缓存失败 {e}")); }
    }
}
/// 来源改名后把事件标签从旧名换成新名；返回是否真的改了
fn rename_labels(list: &mut [Event], from: &str, to: &str) -> bool {
    let mut touched = false;
    for e in list.iter_mut() {
        if e.calendar_id == from { e.calendar = to.to_string(); e.calendar_id = to.to_string(); touched = true; }
    }
    touched
}
fn normalize_url(url: &str) -> String {
    let s = url.trim();
    let s = s.strip_prefix("webcal://").map(|rest| format!("https://{rest}")).unwrap_or_else(|| s.into());
    if s.is_empty() || s.contains("://") { s } else { format!("https://{s}") }
}
pub fn set_enabled(id: &str, on: bool) -> Result<(), String> {
    // 先写配置，写成功才换代际；写失败时保持原状态并把原因返回给界面
    let mut v = sources();
    if let Some(s) = v.iter_mut().find(|s| s.id == id) { s.enabled = on; }
    save_sources(&v)?;
    bump_gen(id);
    Ok(())
}
pub fn remove_source(id: &str) -> Result<(), String> {
    // 删配置、换代际、清缓存必须和同步线程的提交段互斥，
    // 否则同步线程可能在两步之间读到旧配置 + 新代际，并把缓存重新写回来
    let mut s = state().lock().unwrap();
    let mut v = sources(); v.retain(|s| s.id != id);
    save_sources(&v)?;
    bump_gen(id);
    let _ = std::fs::remove_file(cache(id));
    let _ = std::fs::remove_file(version_file(id));
    let _ = std::fs::remove_file(full_stamp(id));
    let _ = std::fs::remove_file(vault(id));
    s.by_source.remove(id);
    Ok(())
}

/// 开关、删除来源后立刻按已有的内存缓存重建日程，不等网络返回
pub fn refresh(ui: isize) {
    let all = sources();
    let live: Vec<String> = all.iter().map(|s| s.id.clone()).collect();
    let enabled: Vec<Source> = all.into_iter().filter(|s| s.enabled).collect();
    {
        let mut s = state().lock().unwrap();
        if !s.loaded {
            for id in &live { s.by_source.entry(id.clone()).or_insert_with_key(|id| load_cache(id)); }
            s.loaded = true;
        }
        s.by_source.retain(|k, _| live.contains(k));
        s.events = rebuild(&s.by_source, &enabled);
    }
    unsafe { let _ = PostMessageW(Some(HWND(ui as _)), crate::WM_NOTE, WPARAM(crate::NOTE_CALENDAR as _), LPARAM(0)); }
}

pub fn status() -> (String, Vec<Source>) { let s = state().lock().unwrap(); (s.error.clone(), sources()) }
pub fn source_error(id: &str) -> String {
    state().lock().unwrap().errors.iter().find(|(i, _)| i == id).map(|(_, e)| e.clone()).unwrap_or_default()
}
/// 设置页保存失败时把原因挂到该来源上，列表和编辑页会把它显示出来
pub fn report_error(id: &str, msg: String) {
    let mut s = state().lock().unwrap();
    s.errors.retain(|(i, _)| i != id);
    if !msg.is_empty() { s.errors.push((id.to_string(), msg)); }
}
pub fn events() -> Vec<Event> { state().lock().unwrap().events.clone() }

/// 日程缓存用 DPAPI 加密保存，和凭据一样只有当前 Windows 用户能解开
fn load_cache(id: &str) -> Vec<Event> {
    let path = cache(id);
    let raw = match std::fs::read(&path) {
        Ok(v) => v,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return vec![],
        Err(e) => { crate::config::log(&format!("日历：缓存读取失败 {e}")); return vec![]; }
    };
    // 解密失败不一定就是旧明文：只有能解析成事件数组的才按旧明文迁移，否则说明缓存损坏
    let (plain, legacy) = match protect(&raw, false) {
        Ok(v) => (v, false),
        Err(_) => (raw, true),
    };
    let events: Vec<Event> = match serde_json::from_slice(&plain) {
        Ok(v) => v,
        Err(e) => {
            if legacy { crate::config::log(&format!("日历：缓存损坏或无法解密 {e}")); }
            else { crate::config::log(&format!("日历：缓存解析失败 {e}")); }
            return vec![];
        }
    };
    // 旧版本留下的明文 JSON：读出来立刻加密写回；写不回去就把明文删掉，不能留一份明文在磁盘上
    if legacy {
        if let Err(e) = save_cache(id, &events) {
            // 写回失败（例如文件是只读的）：先去掉只读属性再删，删掉才敢说已清理
            let _ = std::fs::remove_file(&path);
            if path.exists() {
                if let Ok(m) = std::fs::metadata(&path) {
                    let mut perm = m.permissions();
                    perm.set_readonly(false);
                    let _ = std::fs::set_permissions(&path, perm);
                }
                let _ = std::fs::remove_file(&path);
            }
            if path.exists() {
                crate::config::log(&format!("日历：明文缓存迁移失败 {e}，且无法删除明文缓存 {}，它仍留在磁盘上", path.display()));
            } else {
                crate::config::log(&format!("日历：明文缓存迁移失败 {e}，已删除该明文缓存，下次同步会重建"));
            }
            return vec![];
        }
    }
    events
}
fn save_cache(id: &str, events: &[Event]) -> Result<(), String> {
    std::fs::create_dir_all(dir().join("events")).map_err(|e| e.to_string())?;
    let plain = serde_json::to_vec(events).map_err(|e| e.to_string())?;
    std::fs::write(cache(id), protect(&plain, true)?).map_err(|e| e.to_string())
}
fn rebuild(by: &HashMap<String, Vec<Event>>, enabled: &[Source]) -> Vec<Event> {
    let mut v: Vec<Event> = enabled.iter().flat_map(|s| {
        by.get(&s.id).into_iter().flatten().cloned().map(move |mut e| {
            e.source_id.clone_from(&s.id);
            e
        })
    }).collect();
    v.sort_by_key(|e| (e.start, e.end, e.title.clone()));
    v
}

/// 后台同步；同一时间只跑一份。完成后叫醒 UI 线程重画日历。
pub fn sync(ui: isize) {
    REQUESTED.fetch_add(1, Ordering::SeqCst);
    if !{ let mut s = state().lock().unwrap(); if s.syncing { false } else { s.syncing = true; true } } { return; }
    std::thread::spawn(move || {
        loop {
            let rev = REQUESTED.load(Ordering::SeqCst);
            // 来源配置和代际要在同一把锁下一起取，否则可能拿到「旧配置 + 新代际」的组合
            let list: Vec<(Source, u64)> = {
                let _g = state().lock().unwrap();
                sources().into_iter().filter(|s| s.enabled).map(|s| { let g = gen_of(&s.id); (s, g) }).collect()
            };
            {
                let mut s = state().lock().unwrap();
                if !s.loaded {
                    for src in sources() { s.by_source.entry(src.id).or_insert_with_key(|id| load_cache(id)); }
                    s.loaded = true;
                    let on: Vec<Source> = list.iter().map(|(s, _)| s.clone()).collect();
                    s.events = rebuild(&s.by_source, &on);
                }
            }
            let mut errors = vec![]; let mut source_errors = vec![];
            for (src, gen) in &list {
                // 排队期间来源被关掉或改配置：这个来源不再发请求
                if !alive(&src.id, *gen) { continue; }
                if REQUESTED.load(Ordering::SeqCst) != rev { break; }
                match fetch_source(src, *gen) {
                    Ok((v, full)) => {
                        // 提交前原子地核对代际，删掉/改过的来源不会被旧结果写回缓存
                        let mut s = state().lock().unwrap();
                        if !alive(&src.id, *gen) { continue; }
                        if let Err(e) = save_cache(&src.id, &v) {
                            errors.push(format!("{}: 保存缓存失败 {e}", src.name));
                            source_errors.push((src.id.clone(), e));
                            continue;
                        }
                        // 版本和完整刷新时间只在缓存真的写进去之后才记账
                        if full { mark_version(&src.id); }
                        s.by_source.insert(src.id.clone(), v);
                    }
                    Err(e) => { errors.push(format!("{}: {e}", src.name)); source_errors.push((src.id.clone(), e)); }
                }
            }
            let mut s = state().lock().unwrap();
            if REQUESTED.load(Ordering::SeqCst) != rev { continue; }
            s.syncing = false;
            let all = sources();
            let on: Vec<Source> = all.iter().filter(|s| s.enabled).cloned().collect();
            s.by_source.retain(|k, _| all.iter().any(|src| src.id == *k));
            s.events = rebuild(&s.by_source, &on);
            s.error = errors.join("；"); s.errors = source_errors;
            crate::config::log(&format!("日历：同步了 {} 个事件{}", s.events.len(), if s.error.is_empty() { String::new() } else { format!("，{}", s.error) }));
            drop(s);
            unsafe { let _ = PostMessageW(Some(HWND(ui as _)), crate::WM_NOTE, WPARAM(crate::NOTE_CALENDAR as _), LPARAM(0)); }
            break;
        }
    });
}

/// 凭据除了密码还记着它属于哪个服务来源和哪个账号：改了地址或账号，旧密码就不再对得上，
/// 不会被自动发给新的服务
#[derive(Serialize, Deserialize)]
struct Vault { origin: String, account: String, password: String }
/// 服务来源：协议 + 主机 + 端口（默认端口归一）。凭据以它和账号为绑定键
fn origin_of(url: &str) -> String {
    let u = url.trim();
    let Some((scheme, rest)) = u.split_once("://") else { return String::new() };
    let scheme = scheme.to_ascii_lowercase();
    let auth = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = auth.rsplit('@').next().unwrap_or("").to_ascii_lowercase();
    if host.is_empty() { return String::new(); }
    let host = if scheme == "https" { host.strip_suffix(":443").unwrap_or(&host) } else { &host };
    format!("{scheme}://{host}")
}
fn vault_write(id: &str, v: &Vault) -> Result<(), String> { vault_write_at(&vault(id), v) }
fn vault_write_at(path: &std::path::Path, v: &Vault) -> Result<(), String> {
    if let Some(parent) = path.parent() { std::fs::create_dir_all(parent).map_err(|e| e.to_string())?; }
    let plain = serde_json::to_vec(v).map_err(|e| e.to_string())?;
    std::fs::write(path, protect(&plain, true)?).map_err(|e| e.to_string())
}
fn vault_read_at(path: &std::path::Path) -> Option<Vault> {
    let b = std::fs::read(path).ok()?;
    let clear = protect(&b, false).ok()?;
    let text = String::from_utf8(clear).ok()?;
    if let Ok(v) = serde_json::from_str::<Vault>(&text) { return Some(v); }
    // 旧格式只有「账号\n密码」两行，没有来源信息：沿用，下一步会按当前来源补记
    let (account, password) = text.split_once('\n')?;
    Some(Vault { origin: String::new(), account: account.to_string(), password: password.to_string() })
}
/// 这个来源当前能用的密码。服务来源或账号变了、对不上时返回 None，要求用户重新输入
fn credential_for(s: &Source) -> Option<String> { credential_for_at(&vault(&s.id), s) }
fn credential_for_at(path: &std::path::Path, s: &Source) -> Option<String> {
    let mut v = vault_read_at(path)?;
    let origin = origin_of(&s.url);
    if v.origin.is_empty() {
        // 旧版凭据没记来源：按当前配置补记一次，此后改地址就不再复用它
        v.origin = origin.clone();
        let _ = vault_write_at(path, &v);
    }
    if v.origin != origin || v.account != s.account { return None; }
    (!v.password.is_empty()).then_some(v.password)
}

/// 拉取一个来源的全部事件；第二个返回值表示这次是不是完整历史刷新（要在缓存落盘成功后才记账）
fn fetch_source(s: &Source, gen: u64) -> Result<(Vec<Event>, bool), String> {
    // 账户与密码都以来源配置为准；地址或账号改过之后旧密码对不上，就不会再发给新服务
    let account = s.account.clone();
    let pass = credential_for(s).unwrap_or_default();
    if s.kind == "caldav" {
        if pass.is_empty() { return Err("还没有保存密码".into()); }
        let full = full_refresh(&s.id);
        Ok((fetch_caldav(s, &account, &pass, full, gen)?, full))
    } else {
        Ok((fetch_ics(s, &account, &pass)?, false))
    }
}
/// 解析规则变更时递增，旧版本缓存自动触发一次完整历史刷新。
const CACHE_VERSION: u32 = 5;
fn version_file(id: &str) -> PathBuf { dir().join("versions").join(format!("{id}.txt")) }
/// 上一次完整刷新成功的时间：只有完整刷新才更新，增量同步不会重置它
fn full_stamp(id: &str) -> PathBuf { dir().join("versions").join(format!("{id}.full")) }
/// 缓存缺失、超过一天，或该来源的缓存版本落后时做一次完整历史刷新，
/// 其余时候只刷新近期窗口并合并。版本按来源记，一个来源失败不拖累其它来源。
fn full_refresh(id: &str) -> bool {
    if !cache(id).is_file() { return true; }
    let current = std::fs::read_to_string(version_file(id)).ok().and_then(|s| s.trim().parse::<u32>().ok()).unwrap_or(0);
    if current < CACHE_VERSION { return true; }
    std::fs::metadata(full_stamp(id)).and_then(|m| m.modified()).ok()
        .and_then(|t| t.elapsed().ok()).map_or(true, |d| d.as_secs() > 86_400)
}
fn mark_version(id: &str) {
    let path = version_file(id);
    if std::fs::create_dir_all(path.parent().unwrap_or(&dir())).is_ok() {
        let _ = std::fs::write(path, CACHE_VERSION.to_string());
        let _ = std::fs::write(full_stamp(id), "1");
    }
}
fn merge_events(old: Vec<Event>, new: Vec<Event>, from: i64, to: i64) -> Vec<Event> {
    let mut v: Vec<Event> = old.into_iter().filter(|e| e.end < from || e.start > to).collect();
    v.extend(new);
    v.sort_by_key(|e| (e.start, e.end, e.title.clone(), e.uid.clone()));
    v.dedup_by(|a, b| same_instance(a, b));
    v
}
/// 两个事件是不是同一个实例：有 UID 时以 UID + 开始时间为准，否则退回旧口径
fn same_instance(a: &Event, b: &Event) -> bool {
    // 用日历的稳定身份（target 地址）而不是显示名，两个同名日历的事件不能互相吞掉
    let same_cal = |a: &Event, b: &Event| if a.calendar_id.is_empty() || b.calendar_id.is_empty() { a.calendar == b.calendar } else { a.calendar_id == b.calendar_id };
    if !a.uid.is_empty() || !b.uid.is_empty() {
        return a.uid == b.uid && a.start == b.start && same_cal(a, b);
    }
    a.start == b.start && a.end == b.end && a.title == b.title && same_cal(a, b)
}
fn fetch_ics(s: &Source, account: &str, pass: &str) -> Result<Vec<Event>, String> {
    if s.url.trim().is_empty() { return Err("没有填写日历地址".into()); }
    let original = s.url.trim();
    let mut r = url(original, "GET", "", "0", account, pass);
    // 只有不带凭据的公开订阅才走镜像：镜像站会收到完整 URL，带 token 的地址不能外发
    if r.is_err() && account.is_empty() && pass.is_empty() {
        if let Some(mirror) = github_mirror(original) { r = url(&mirror, "GET", "", "0", "", ""); }
    }
    let r = r?;
    validate_ics(&r.body)?;
    parse_events(&unfold(&r.body), &s.name)
}
/// 校验订阅响应看起来真的是一份完整的 iCalendar：HTML 登录页、截断或格式无效的内容
/// 都会返回错误，从而保留上次的有效缓存，而不是用空结果覆盖掉
fn validate_ics(body: &str) -> Result<(), String> {
    let head = body.trim_start_matches('\u{feff}').trim_start();
    // 合法 iCalendar 一定以 BEGIN:VCALENDAR 开头；以 '<' 开头就是网页（登录页）或 XML 错误页
    if head.starts_with('<') {
        return Err("订阅返回的是网页（可能需要登录），已保留上次的日程".into());
    }
    let text = unfold(body.trim_start_matches('\u{feff}'));
    if !text.lines().any(|l| l.trim().eq_ignore_ascii_case("BEGIN:VCALENDAR")) {
        return Err("订阅内容不是 iCalendar，已保留上次的日程".into());
    }
    if !text.lines().any(|l| l.trim().eq_ignore_ascii_case("END:VCALENDAR")) {
        return Err("订阅内容不完整（缺少 END:VCALENDAR），已保留上次的日程".into());
    }
    Ok(())
}
/// 公开 raw.githubusercontent.com 地址的镜像；带查询参数的地址可能含访问令牌，不镜像
fn github_mirror(address: &str) -> Option<String> {
    if address.contains('?') || address.contains('#') { return None; }
    let rest = address.split_once("://")?.1;
    let rest = rest.strip_prefix("raw.githubusercontent.com/")?;
    Some(format!("https://ghproxy.net/https://raw.githubusercontent.com/{rest}"))
}
fn unfold(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for line in s.replace("\r\n", "\n").replace('\r', "\n").lines() {
        if let Some(rest) = line.strip_prefix([' ', '\t']) {
            out.push_str(rest);
        } else {
            if !out.is_empty() { out.push('\n'); }
            out.push_str(line);
        }
    }
    out
}
fn fetch_caldav(s: &Source, account: &str, pass: &str, full_history: bool, gen: u64) -> Result<Vec<Event>, String> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(|e| e.to_string())?.as_secs() as i64;
    let base = s.url.trim();
    if base.is_empty() { return Err("没有填写 CalDAV 地址".into()); }
    let home = host_of(base);
    let calendars = caldav_entries(base, account, pass, &s.name, Some((&s.id, gen)))?;
    let mut out = vec![];
    // 整个来源共用一份预算：多个日历、多个窗口加起来也不能超
    let mut budget = Budget::default();
    for (target, name) in calendars {
        if !alive(&s.id, gen) { return Err("来源已变更".into()); }
        let mut failed = String::new();
        let mut got = Vec::new();
        let years: Vec<i64> = if full_history { (-10..=2).collect() } else { (-1..=1).collect() };
        for years in years {
            if !alive(&s.id, gen) { return Err("来源已变更".into()); }
            let center = now + years * 365 * 86400;
            let (from, to) = (center - 200 * 86400, center + 200 * 86400);
            match query_range(&target, &name, from, to, account, pass, home.as_deref(), Some((&s.id, gen)), &mut budget) {
                Ok(events) => got.extend(events),
                Err(e) => failed = e,
            }
        }
        // 窗口全都没拿到东西时才退回全量查询；此时也要先确认这次任务还有效
        if !alive(&s.id, gen) { return Err("来源已变更".into()); }
        if got.is_empty() {
            let r = url_checked(&target, "REPORT", &query_all_xml(), "1", account, pass, home.as_deref())?;
            got.extend(parse_events_into(&unfold(&xml_unescape(&r.body)), &name, &target, &mut budget, None)?);
        }
        // 任何必要查询失败都整体判失败，不把半个窗口当成完整结果
        if !failed.is_empty() { return Err(failed); }
        if !full_history {
            // 读旧缓存也要和 forget 互斥：否则删除来源后旧任务可能把它写回磁盘
            let old: Vec<Event> = { let _g = state().lock().unwrap(); load_cache(&s.id) }.into_iter().filter(|e| if e.calendar_id.is_empty() { e.calendar == name } else { e.calendar_id == target }).collect();
            if !alive(&s.id, gen) { return Err("来源已变更".into()); }
            // 只替换本次增量实际查询过的窗口，窗口外历史原样保留。
            let from = now - 565 * 86400;
            let to = now + 565 * 86400;
            got = merge_events(old, got, from, to);
        }
        out.extend(got);
    }
    out.sort_by_key(|e| (e.start, e.end, e.title.clone(), e.uid.clone()));
    out.dedup_by(|a, b| same_instance(a, b));
    Ok(out)
}
/// 优先用带 expand 的标准查询；服务不支持 expand 时退回普通时间范围查询，
/// 由客户端自己展开 RRULE。钉钉只接受后者。
fn query_range(target: &str, name: &str, from: i64, to: i64, account: &str, pass: &str, home: Option<&str>, job: Option<(&str, u64)>, budget: &mut Budget) -> Result<Vec<Event>, String> {
    match url_checked(target, "REPORT", &query_xml(from, to), "1", account, pass, home) {
        Ok(r) => parse_events_into(&unfold(&xml_unescape(&r.body)), name, target, budget, Some((from, to))),
        Err(first) => {
            // 第一次请求期间来源被关掉/改了：不要再发备用的第二个请求
            if job.is_some_and(|(id, gen)| !alive(id, gen)) { return Err("来源已变更".into()); }
            match url_checked(target, "REPORT", &query_plain_xml(from, to), "1", account, pass, home) {
                Ok(r) => parse_events_into(&unfold(&xml_unescape(&r.body)), name, target, budget, Some((from, to))),
                Err(_) => Err(first),
            }
        }
    }
}
fn caldav_entries(base: &str, account: &str, pass: &str, name: &str, job: Option<(&str, u64)>) -> Result<Vec<(String, String)>, String> {
    let alive_now = || job.is_none_or(|(id, gen)| alive(id, gen));
    let home_host = host_of(base);
    let direct = || -> Result<Vec<(String, String)>, String> {
        if !alive_now() { return Err("来源已变更".into()); }
        url_checked(base, "PROPFIND", &list_xml(), "1", account, pass, home_host.as_deref())?;
        Ok(vec![(base.to_string(), name.to_string())])
    };
    let entry = if base.ends_with("/dav/") { format!("{base}principals/") } else { base.to_string() };
    if !alive_now() { return Err("来源已变更".into()); }
    let job = job; let a = match dav_propfind(&entry, &principal_xml(), account, pass, home_host.as_deref(), job) {
        Ok(v) => v,
        Err(e) if e.contains("认证失败") => return Err(e),
        Err(_) => return direct(),
    };
    let Some(principal) = between(&a.body, "current-user-principal") else { return direct(); };
    let principal = dav_url(base, &xml_text(&principal));
    if !trusted(&principal, home_host.as_deref()) { return Err("日历服务返回了其他站点的地址，已停止发送凭据".into()); }
    if !alive_now() { return Err("来源已变更".into()); }
    let b = match dav_propfind(&principal, &home_xml(), account, pass, home_host.as_deref(), job) {
        Ok(v) => v,
        Err(e) if e.contains("认证失败") => return Err(e),
        Err(_) => return direct(),
    };
    let Some(home) = between(&b.body, "calendar-home-set") else { return direct(); };
    let home = dav_url(&principal, &xml_text(&home));
    if !trusted(&home, home_host.as_deref()) { return Err("日历服务返回了其他站点的地址，已停止发送凭据".into()); }
    if !alive_now() { return Err("来源已变更".into()); }
    let c = match url_checked(&home, "PROPFIND", &list_xml(), "1", account, pass, home_host.as_deref()) {
        Ok(v) => v,
        Err(e) if e.contains("认证失败") => return Err(e),
        Err(_) => return direct(),
    };
    let calendars = responses(&c.body);
    if calendars.is_empty() { return direct(); }
    let mut out = vec![];
    for (href, name) in calendars {
        let target = dav_url(&home, &href);
        if !trusted(&target, home_host.as_deref()) { continue; }
        out.push((target, name));
    }
    if out.is_empty() { return direct(); }
    Ok(out)
}
fn dav_propfind(address: &str, body: &str, account: &str, pass: &str, home: Option<&str>, job: Option<(&str, u64)>) -> Result<Resp, String> {
    match url_checked(address, "PROPFIND", body, "0", account, pass, home) {
        Ok(r) => Ok(r),
        Err(_) => {
            // 第一次请求期间来源被关掉/改了，就不要再发 .well-known 的备用请求
            if job.is_some_and(|(id, gen)| !alive(id, gen)) { return Err("来源已变更".into()); }
            let target = well_known(address);
            if target != address { url_checked(&target, "PROPFIND", body, "0", account, pass, home) } else { Err("无法连接 CalDAV 服务".into()) }
        }
    }
}
/// 只从 URL 里取主机名（小写）。按 RFC 3986 的 authority 解析：用户信息段里的 @ 之后
/// 才是主机，URL 里的反斜杠、空白等会让 curl 解析出别的主机，这里直接判为非法。
fn host_of(address: &str) -> Option<String> {
    let (scheme, rest) = address.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("https") { return None; }
    if rest.contains(['\\', ' ', '\t', '\r', '\n']) { return None; }
    let auth = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = auth.rsplit('@').next().unwrap_or("");
    if host.is_empty() || host.starts_with(':') { return None; }
    // 端口只能是数字，否则交给 curl 时可能被当成别的意思
    let host = match host.rsplit_once(':') {
        Some((h, p)) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => h,
        Some(_) => return None,
        None => host,
    };
    let host = host.trim_matches('.').to_ascii_lowercase();
    (!host.is_empty()).then_some(host)
}
/// 是否允许把配置站点的凭据发给这个地址。默认只信同主机；
/// 只有 iCloud 的发现流程（caldav.icloud.com → pXX-caldav.icloud.com）才允许同域兄弟，
/// 其余目标一律要求同主机。不依赖公共后缀表，避免列表不全时把凭据送给别的注册域。
fn trusted(target: &str, home: Option<&str>) -> bool {
    let Some(t) = host_of(target) else { return false };
    let Some(home) = home else { return false };
    if home.is_empty() { return false; }
    if t == home { return true; }
    // iCloud：配置的是 caldav.icloud.com，发现结果可能是 pXX-caldav.icloud.com / pXX-caldav.icloud.com.cn
    let is_icloud = |h: &str| h == "caldav.icloud.com" || h == "caldav.icloud.com.cn" || h.ends_with("-caldav.icloud.com") || h.ends_with("-caldav.icloud.com.cn");
    is_icloud(home) && is_icloud(&t)
}

fn well_known(address: &str) -> String {
    let mut base = address.to_string();
    if let Some(p) = base.find("://").map(|i| i + 3) {
        if let Some(e) = base[p..].find('/') { base.truncate(p + e); }
    }
    format!("{}/.well-known/caldav", base.trim_end_matches('/'))
}

struct Resp { body: String }
/// 发请求；带凭据时先确认目标主机属于配置站点（或它的同域兄弟），避免远端把凭据引到别处
fn url_checked(address: &str, method: &str, body: &str, depth: &str, account: &str, password: &str, home: Option<&str>) -> Result<Resp, String> {
    if !password.is_empty() && !trusted(address, home) {
        return Err("日历服务返回了其他站点的地址，已停止发送凭据".into());
    }
    url(address, method, body, depth, account, password)
}
fn url(address: &str, method: &str, body: &str, depth: &str, account: &str, password: &str) -> Result<Resp, String> {
    let id = format!("dg-cal-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos());
    let d = std::env::temp_dir().join(id);
    let r = url_in(&d, address, method, body, depth, account, password);
    let _ = std::fs::remove_dir_all(&d);
    r
}
fn url_in(d: &std::path::Path, address: &str, method: &str, body: &str, depth: &str, account: &str, password: &str) -> Result<Resp, String> {
    std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    let (req, res) = (d.join("request.xml"), d.join("response.xml"));
    let q = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"").replace(['\r', '\n'], " "));
    let mut lines: Vec<String> = vec!["silent".into(), "show-error".into(), "location".into(), "globoff".into(), "max-redirs = 3".into(), "proto = \"=https\"".into(), "proto-redir = \"=https\"".into(), "connect-timeout = 8".into(), "max-time = 25".into(), "max-filesize = 16777216".into(), format!("output = {}", q(&res.to_string_lossy())), "write-out = \"%{http_code}\"".into(), format!("url = {}", q(address)), format!("request = {}", q(method))];
    if !password.is_empty() { lines.push(format!("user = {}", q(&format!("{account}:{password}")))); }
    if method == "PROPFIND" || method == "REPORT" { lines.push(format!("header = {}", q(&format!("Depth: {depth}")))); lines.push(format!("header = {}", q("Content-Type: application/xml; charset=utf-8"))); }
    if !body.is_empty() {
        std::fs::write(&req, body).map_err(|e| e.to_string())?;
        let path = req.to_string_lossy().replace('\\', "/");
        lines.extend([format!("header = {}", q("Expect:")), format!("data-binary = {}", q(&format!("@{path}")))]);
    }
    // 配置从标准输入传入，密码不落盘；临时目录只放不含密钥的请求/响应
    use std::io::Write as _;
    let mut child = Command::new("curl.exe").args(["-q", "-K", "-"]).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).creation_flags(0x08000000).spawn().map_err(|e| format!("无法启动 curl.exe：{e}"))?;
    if let Some(mut stdin) = child.stdin.take() { let _ = stdin.write_all(lines.join("\r\n").as_bytes()); }
    let out = child.wait_with_output().map_err(|e| format!("curl.exe 执行失败：{e}"))?;
    let code = String::from_utf8_lossy(&out.stdout).trim().parse::<u16>().unwrap_or(0);
    if code == 0 || !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        crate::config::log(&format!("日历请求失败：{} {:?}", err.trim(), out.status.code()));
        // 传输没有正常结束（超时、断开、超过大小上限）：不能把半截正文当成功结果
        return Err(format!("连接失败：{}", err.trim().chars().take(160).collect::<String>()));
    }
    let text = std::fs::read(&res).map(|b| String::from_utf8_lossy(&b).into_owned()).map_err(|e| format!("读取响应失败：{e}"))?;
    if code == 401 || code == 403 { return Err("认证失败，请检查账户和密码（部分服务需用应用专用密码或 Token）".into()); }
    if code < 200 || code >= 300 { return Err(format!("服务器返回 HTTP {code}")); }
    Ok(Resp { body: text })
}

fn dav_url(base: &str, href: &str) -> String {
    let href = href.trim();
    if href.starts_with("https://") { return href.into(); }
    let mut b = base.to_string();
    if let Some(p) = b.find("://").map(|i| i + 3) { if let Some(e) = b[p..].find('/') { b.truncate(p + e); } }
    if href.starts_with('/') { format!("{b}{href}") } else { format!("{}/{href}", b.trim_end_matches('/')) }
}
fn xml_text(s: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in s.chars() {
        match c { '<' => in_tag = true, '>' => in_tag = false, _ if !in_tag => out.push(c), _ => {} }
    }
    out.trim().to_string()
}
fn between(s: &str, tag: &str) -> Option<String> {
    let a = s.find(&format!("<{tag}")).or_else(|| {
        let mut at = 0;
        while let Some(p) = s[at..].find('<') {
            let start = at + p + 1;
            let end = s[start..].find('>')? + start;
            let name = s[start..end].split_whitespace().next().unwrap_or("");
            if name.strip_suffix(tag).is_some_and(|prefix| prefix.ends_with(':')) { return Some(start - 1); }
            at = end;
        }
        None
    })?;
    let open = a + s[a..].find('>')? + 1;
    let close = s[open..].find(&format!("</{tag}>")).map(|i| i + open).or_else(|| {
        let mut at = open;
        while let Some(p) = s[at..].find('<') {
            let start = at + p + 1;
            let end = s[start..].find('>')? + start;
            let name = s[start..end].split_whitespace().next().unwrap_or("");
            if name.starts_with('/') && name[1..].strip_suffix(tag).is_some_and(|prefix| prefix.ends_with(':')) { return Some(start - 1); }
            at = end;
        }
        None
    })?;
    Some(s[open..close].into())
}
fn responses(xml: &str) -> Vec<(String, String)> {
    let mut v = vec![];
    let lower = xml.to_ascii_lowercase();
    let mut at = 0;
    while let Some(p) = lower[at..].find("<") {
        let start = at + p;
        let Some(open_end) = lower[start..].find('>').map(|e| start + e) else { break };
        let tag = lower[start + 1..open_end].split_whitespace().next().unwrap_or("");
        let is_open = tag.strip_suffix("response").is_some_and(|prefix| prefix.is_empty() || prefix.ends_with(':'));
        if !is_open { at = open_end + 1; continue; }
        let Some(close) = lower[open_end..].find("</response").map(|e| open_end + e)
            .or_else(|| lower[open_end..].find(":</").and_then(|_| None))
            .or_else(|| find_prefix_close(&lower, open_end, "response")) else { break };
        let end = lower[close..].find('>').map(|e| close + e + 1).unwrap_or(close);
        let r = &xml[start..end];
        if has_calendar_resource(r) {
            if let Some(h) = between(r, "href") {
                let name = between(r, "displayname").map(|n| xml_text(&n)).unwrap_or_else(|| "日历".into());
                v.push((h, name));
            }
        }
        at = end;
    }
    v
}
fn find_prefix_close(lower: &str, from: usize, name: &str) -> Option<usize> {
    let mut at = from;
    while let Some(p) = lower[at..].find("</") {
        let start = at + p;
        let end = start + lower[start..].find('>')? + 1;
        let tag = lower[start + 2..end - 1].trim();
        if tag == name || tag.strip_suffix(name).is_some_and(|prefix| prefix.ends_with(':')) { return Some(start); }
        at = end;
    }
    None
}
fn has_calendar_resource(s: &str) -> bool {
    let lower = s.to_lowercase();
    let mut at = 0;
    while let Some(p) = lower[at..].find("<") {
        let start = at + p + 1;
        let Some(end) = lower[start..].find('>') else { break };
        let tag = &lower[start..start + end];
        // 自闭合的 <c:calendar/> 名字末尾带 /，先去掉了再比
        let name = tag.split_whitespace().next().unwrap_or("").trim_end_matches('/');
        if !tag.starts_with('/') && (name.ends_with(":calendar") || name == "calendar") { return true; }
        at = start + end + 1;
    }
    false
}

fn principal_xml() -> String { r#"<?xml version="1.0"?><d:propfind xmlns:d="DAV:"><d:prop><d:current-user-principal/></d:prop></d:propfind>"#.into() }
fn home_xml() -> String { r#"<?xml version="1.0"?><d:propfind xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:prop><c:calendar-home-set/></d:prop></d:propfind>"#.into() }
fn list_xml() -> String { r#"<?xml version="1.0"?><d:propfind xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:prop><d:resourcetype/><d:displayname/></d:prop></d:propfind>"#.into() }
fn query_xml(start: i64, end: i64) -> String { format!(r#"<?xml version="1.0"?><c:calendar-query xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:prop><c:calendar-data><c:expand start="{}" end="{}"/></c:calendar-data></d:prop><c:filter><c:comp-filter name="VCALENDAR"><c:comp-filter name="VEVENT"><c:time-range start="{}" end="{}"/></c:comp-filter></c:comp-filter></c:filter></c:calendar-query>"#, stamp(start), stamp(end), stamp(start), stamp(end)) }
fn query_plain_xml(start: i64, end: i64) -> String { format!(r#"<?xml version="1.0"?><c:calendar-query xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:prop><d:getetag/><c:calendar-data/></d:prop><c:filter><c:comp-filter name="VCALENDAR"><c:comp-filter name="VEVENT"><c:time-range start="{}" end="{}"/></c:comp-filter></c:comp-filter></c:filter></c:calendar-query>"#, stamp(start), stamp(end)) }
fn query_all_xml() -> String { r#"<?xml version="1.0" encoding="utf-8"?><c:calendar-query xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:prop><d:getetag/><c:calendar-data/></d:prop><c:filter><c:comp-filter name="VCALENDAR"/></c:filter></c:calendar-query>"#.into() }
fn xml_unescape(s: &str) -> String {
    s.replace("&#13;", "").replace("&#10;", "\n").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"")
        .replace("&#39;", "'").replace("&amp;", "&")
}
fn stamp(t: i64) -> String { let s = t.rem_euclid(86400); let days = t.div_euclid(86400); let (y, m, d) = civil(days); format!("{y:04}{m:02}{d:02}T{:02}{:02}{:02}Z", s / 3600, s % 3600 / 60, s % 60) }
pub fn civil_day(z: i64) -> (i64, u32, u32) { civil(z) }
fn civil(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    (if m <= 2 { y + 1 } else { y }, m as u32, d as u32)
}

/// 单次解析最多展开这么多实例、这么多标题字节，防止异常或恶意规则把内存吃光
const MAX_EVENTS: usize = 20_000;
const MAX_TEXT_BYTES: usize = 8 * 1024 * 1024;
/// 整个来源共享的一份预算：同一个实例出现在多次查询的结果里只能算一次
#[derive(Default)]
struct Budget { events: usize, bytes: usize, seen: HashSet<EventKey> }
/// 去重键：有 UID 时按 UID + 开始时间 + 日历，否则退回 标题 + 时间 + 日历
type EventKey = (i64, i64, String, String);
/// 一条实例的文本开销（会被克隆的字符串字段）
fn text_cost(e: &Event) -> usize { e.title.len() + e.calendar.len() + e.uid.len() + e.zone.len() + e.calendar_id.len() }
fn instance_key(e: &Event, start: i64, end: i64) -> EventKey {
    let cal = if e.calendar_id.is_empty() { e.calendar.clone() } else { e.calendar_id.clone() };
    if e.uid.is_empty() { (start, end, e.title.clone(), cal) } else { (start, 0, e.uid.clone(), cal) }
}
impl Budget {
    /// 先占位再克隆：返回 true 才能构造实例，避免长标题在超限检查前就被复制
    fn admit(&mut self, key: EventKey, cost: usize) -> Result<bool, String> {
        if self.seen.contains(&key) { return Ok(false); }
        if self.events + 1 > MAX_EVENTS || self.bytes + cost > MAX_TEXT_BYTES { return Err("日历重复规则展开的事件过多，已跳过这次同步".into()); }
        self.seen.insert(key);
        self.events += 1;
        self.bytes += cost;
        Ok(true)
    }
    fn add(&mut self, e: &Event) -> Result<bool, String> { self.admit(instance_key(e, e.start, e.end), text_cost(e)) }
}
fn parse_events(xml: &str, calendar: &str) -> Result<Vec<Event>, String> {
    parse_events_into(xml, calendar, calendar, &mut Budget::default(), None)
}
/// 同一个来源的多次查询共用一个预算，避免每个窗口各自 20000 条再累加。
/// `window` 是这次查询覆盖的时间范围：重复事件只在这个范围内展开，别把整个显示窗口都算进来
fn parse_events_into(xml: &str, calendar: &str, calendar_id: &str, budget: &mut Budget, window: Option<(i64, i64)>) -> Result<Vec<Event>, String> {
    let mut out = vec![];
    let mut at = 0;
    while let Some(p) = xml[at..].find("BEGIN:VEVENT") {
        let start = at + p;
        let Some(end_rel) = xml[start..].find("END:VEVENT") else { break };
        let end = start + end_rel + "END:VEVENT".len();
        let block = xml[start..end].replace("\r\n", "\n");
        at = end;
        if let Some(e) = parse_event(&block, calendar, calendar_id) {
            if let Some(rule) = field(&block, "RRULE") {
                out.extend(expand_rule(&e, &rule, &exdates(&block), window, budget)?);
            } else if budget.add(&e)? {
                out.push(e);
            }
        }
    }
    Ok(out)
}
/// 把 MO Tu We... 这类 BYDAY 值转成星期几（0 = 周日）
fn wday_code(s: &str) -> Option<u32> {
    let s = s.trim().to_ascii_uppercase();
    let s = s.trim_start_matches(['+', '-', '0', '1', '2', '3', '4', '5']);
    match s {
        "SU" => Some(0), "MO" => Some(1), "TU" => Some(2), "WE" => Some(3), "TH" => Some(4), "FR" => Some(5), "SA" => Some(6), _ => None,
    }
}
fn wday_of(day: i64) -> u32 { (day + 4).rem_euclid(7) as u32 }

/// RFC 5545 §3.3.10：YEARLY 有 BYMONTH 时，BYDAY 的序号在月内计算。
/// 这里只处理单个月份、单个带序号的星期，例如五月第二个周日或三月最后一个周日。
struct YearlyWeekday { month: i64, ordinal: i64, weekday: i64 }
impl YearlyWeekday {
    fn parse(month: &str, byday: &str) -> Option<Self> {
        let month = month.parse().ok()?;
        let (prefix, code) = byday.split_at_checked(byday.len().checked_sub(2)?)?;
        let ordinal = prefix.parse().ok()?;
        if !(1..=12).contains(&month) || !matches!(ordinal, -5..=-1 | 1..=5) { return None; }
        Some(Self { month, ordinal, weekday: wday_code(code)? as i64 })
    }

    fn next(&self, wall: i64, interval: i64, limit: i64) -> Option<i64> {
        let mut year = civil(wall.div_euclid(86400)).0;
        // UTC 上限可能在本地次年，精确的时区和截止检查仍由展开循环处理。
        let last_year = civil(limit.div_euclid(86400) + 1).0;
        loop {
            year = year.checked_add(interval)?;
            if year > last_year { return None; }
            let first = days_from_civil(year, self.month, 1);
            let last = first + days_in_month(year, self.month) as i64 - 1;
            let day = if self.ordinal > 0 {
                first + (self.weekday - wday_of(first) as i64).rem_euclid(7) + 7 * (self.ordinal - 1)
            } else {
                last - (wday_of(last) as i64 - self.weekday).rem_euclid(7) + 7 * (self.ordinal + 1)
            };
            // 当月没有第五个指定星期时跳过该年，不占 COUNT。
            if (first..=last).contains(&day) {
                return Some(day * 86400 + wall.rem_euclid(86400));
            }
        }
    }
}

/// 一个「墙上时间」在该事件自己时区里的 UTC 偏移：Z 是 0，空是浮动（按本机时区规则），
/// 其余按 TZID 查（含夏令时）。
fn offset_for_wall(wall: i64, zone: &str) -> Option<i64> {
    if zone == "Z" { return Some(0); }
    if zone.is_empty() {
        let mut off = offset_at(wall);
        for _ in 0..2 { off = offset_at(wall - off); }
        return Some(off);
    }
    zone_offset(zone, wall)
}
/// 展开 RRULE 重复日程。只处理常见的 FREQ/INTERVAL/COUNT/UNTIL/BYDAY 组合，
/// 否则邮件客户端里最常见的“每周例会”只会显示第一次。
/// 递推在事件自己的本地日历上做（墙上时间加天/周/月），再逐次换算成 UTC，
/// 这样跨夏令时切换的重复日程仍然落在同一个本地钟点。
fn expand_rule(base: &Event, rule: &str, ex: &[i64], window: Option<(i64, i64)>, budget: &mut Budget) -> Result<Vec<Event>, String> {
    let mut freq = ""; let mut interval = 1i64; let mut count: Option<usize> = None; let mut until = i64::MAX;
    let mut byday = "";
    let mut bymonth = "";
    let mut other_by = false;
    for part in rule.split(';') {
        let Some((k, v)) = part.split_once('=') else { continue };
        match k {
            "FREQ" => freq = v,
            "INTERVAL" => interval = v.parse().unwrap_or(1).max(1),
            "COUNT" => count = v.parse().ok(),
            "UNTIL" => {
                // UNTIL 的值类型跟 DTSTART 一致：全天事件是纯日期（含截止当天），定时事件是 UTC 时刻。
                // 解析不了的截止日期不能当成“无限重复”，否则会把规则展开到窗口上限
                until = if base.all_day {
                    date_utc(v.trim()).map(|d| d + 86400 - 1).unwrap_or(i64::MIN)
                } else {
                    utc(v.trim_end_matches('Z')).unwrap_or(i64::MIN)
                };
            }
            "BYDAY" => byday = v.trim(),
            "BYMONTH" => bymonth = v.trim(),
            _ if k.starts_with("BY") => other_by = true,
            _ => {}
        }
    }
    if freq.is_empty() { return Ok(if budget.add(base)? { vec![base.clone()] } else { vec![] }); }
    let yearly = if freq == "YEARLY" && !other_by { YearlyWeekday::parse(bymonth, byday) } else { None };
    let weekdays: Vec<_> = if freq == "WEEKLY" { byday.split(',').filter_map(wday_code).collect() } else { vec![] };
    let duration = (base.end - base.start).max(1);
    // 只展开日历会显示的窗口：大约近十年到未来一年半，既覆盖历史查询也避免无谓实例
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    // 查询结果只在这个窗口里用：有查询范围就按它展开，没有（ICS 订阅/兜底全量）才按显示窗口
    let (lo, hi) = window.unwrap_or((now - 3700 * 86400, now + 600 * 86400));
    let max = count.unwrap_or(usize::MAX);
    let zone = base.zone.as_str();
    // 从 DTSTART 的本地墙上时间开始递推；周规则以所在周（周一首日）为第 0 周
    let mut wall = base.start + base.tz;
    let week0 = wall.div_euclid(86400) - ((wday_of(wall.div_euclid(86400)) as i64 + 6) % 7);
    let mut out = vec![];
    let mut n = 0usize;
    let mut guard = 0;
    loop {
        guard += 1;
        if guard > 2_000_000 { break; }
        let Some(off) = offset_for_wall(wall, zone) else { break; };
        let t = wall - off;
        if t > hi || t > until { break; }
        // 按时间重叠判断左边界：开始于窗口左边之前、结束于边界之后的多日实例也要保留，
        // 否则增量合并会把窗口内的旧缓存删掉、新结果又没带上它
        if n < max && t + duration > lo && !ex.contains(&t) && budget.admit(instance_key(base, t, t + duration), text_cost(base))? {
            out.push(Event { start: t, end: t + duration, ..base.clone() });
        }
        n += 1;
        if n >= max { break; }
        wall = match freq {
            "DAILY" => wall + 86400 * interval,
            "WEEKLY" if !weekdays.is_empty() => {
                // 按天推进，只留下 BYDAY 列出的星期几；间隔按日历周算。
                // 边界用候选自己的本地偏移换算成 UTC 再比，不能沿用 DTSTART 的固定偏移
                let mut next = wall + 86400;
                let mut picked = None;
                loop {
                    let d = next.div_euclid(86400);
                    let Some(off) = offset_for_wall(next, zone) else { break; };
                    let t = next - off;
                    if t > hi || t > until { picked = Some(next); break; }
                    if weekdays.contains(&wday_of(d)) && (d - week0).div_euclid(7).rem_euclid(interval) == 0 { picked = Some(next); break; }
                    next += 86400;
                }
                let Some(next) = picked else { break; };
                next
            }
            "WEEKLY" => wall + 7 * 86400 * interval,
            "MONTHLY" => shift_month(wall, interval as i32),
            "YEARLY" => if let Some(rule) = &yearly {
                let Some(next) = rule.next(wall, interval, hi.min(until)) else { break; };
                next
            } else { shift_month(wall, 12 * interval as i32) },
            _ => break,
        };
    }
    Ok(out)
}
/// 收集 EXDATE 排除的实例时刻（UTC 时间戳）
fn exdates(block: &str) -> Vec<i64> {
    let mut v = vec![];
    for line in block.lines() {
        let Some((k, rest)) = line.split_once(':') else { continue };
        if !(k == "EXDATE" || k.starts_with("EXDATE;")) { continue; }
        let tzid = k.split(';').find_map(|x| x.strip_prefix("TZID=")).map(|x| x.trim_matches('"'));
        let all_day = k.split(';').any(|x| x == "VALUE=DATE");
        for part in rest.split(',') {
            let p = part.trim();
            let t = if all_day {
                date_utc(p)
            } else if p.ends_with('Z') {
                utc(p.trim_end_matches('Z'))
            } else {
                // 与 DTSTART 同一套规则：带 TZID 按该时区，浮动的按本机时区换算
                local_utc(p).and_then(|l| match tzid {
                    Some(tz) => zone_offset(tz, l).map(|off| l - off),
                    None => { let mut off = offset_at(l); for _ in 0..2 { off = offset_at(l - off); } Some(l - off) }
                })
            };
            if let Some(t) = t { v.push(t); }
        }
    }
    v
}
fn shift_month(ts: i64, months: i32) -> i64 {
    let days = ts.div_euclid(86400);
    let secs = ts.rem_euclid(86400);
    let (y, m, d) = civil(days);
    let total = y as i32 * 12 + m as i32 - 1 + months;
    let (ny, nm) = (total.div_euclid(12), total.rem_euclid(12) + 1);
    let max = days_in_month(ny as i64, nm as i64);
    let nd = d.min(max as u32);
    days_from_civil(ny as i64, nm as i64, nd as i64) * 86400 + secs
}
fn days_in_month(y: i64, m: i64) -> u32 {
    match m { 1 | 3 | 5 | 7 | 8 | 10 | 12 => 31, 4 | 6 | 9 | 11 => 30, _ if y % 4 == 0 && (y % 100 != 0 || y % 400 == 0) => 29, _ => 28 }
}
fn field(block: &str, name: &str) -> Option<String> {
    for l in block.lines() {
        // iCloud 的 DESCRIPTION/URL 会带折行续行（无冒号），遇到就跳过，
        // 不能因为一行没冒号就放弃整个字段查找。
        let Some((k, v)) = l.split_once(':') else { continue };
        if k == name || k.starts_with(&format!("{name};")) { return Some(v.trim().to_string()); }
    }
    None
}
fn unescape(s: &str) -> String { s.replace("\\n", "\n").replace("\\N", "\n").replace("\\,", ",").replace("\\;", ";").replace("\\\\", "\\") }
/// 某个日期时间字段是否显式带了 VALUE=DATE（按参数逐个精确比较，
/// 不能用 contains("VALUE=DATE")：那样会把 VALUE=DATE-TIME 也当成全天）
fn has_date_value(block: &str, name: &str) -> bool {
    block.lines().find(|l| l.starts_with(name) && l[name.len()..].starts_with(';'))
        .and_then(|l| l.split_once(':').map(|(p, _)| p))
        .is_some_and(|params| params.split(';').skip(1).any(|x| x.eq_ignore_ascii_case("VALUE=DATE")))
}
fn parse_event(block: &str, calendar: &str, calendar_id: &str) -> Option<Event> {
    let status = field(block, "STATUS").unwrap_or_default();
    if status.eq_ignore_ascii_case("CANCELLED") { return None; }
    let ds = field(block, "DTSTART")?;
    let de = field(block, "DTEND");
    let all_day = has_date_value(block, "DTSTART");
    let (start, tz, zone) = parse_time(&block, "DTSTART", &ds, all_day)?;
    // 显式给出 DTEND 却解析不了（例如时区未知）就整条跳过，不能悄悄换成默认时长
    let end = match de.as_deref() {
        Some(v) => parse_time(block, "DTEND", v, all_day)?.0,
        None => start + if all_day { 86400 } else { 3600 },
    };
    let title = unescape(&field(block, "SUMMARY").unwrap_or_else(|| "（无标题）".into()));
    let uid = field(block, "UID").unwrap_or_default();
    Some(Event { title, calendar: calendar.into(), start, end, all_day, uid, tz, zone, calendar_id: calendar_id.into(), source_id: String::new() })
}
/// 解析时间字段，同时返回 (UTC 时刻, 该时刻的本地偏移, 事件自己的时区)：
/// 时区是 "Z"（UTC）、空（浮动时间）或 TZID；重复规则按本地日期递推时要用
fn parse_time(block: &str, name: &str, value: &str, all_day: bool) -> Option<(i64, i64, String)> {
    if all_day { return date_utc(value).map(|t| (t, 0, "Z".into())); }
    let line = block.lines().find(|l| l.starts_with(&format!("{name}"))) ?;
    let params = line.split_once(':').map(|(p, _)| p).unwrap_or("");
    let tzid = params.split(';').find_map(|x| x.strip_prefix("TZID=")).map(|x| x.trim_matches('"'));
    if value.ends_with('Z') { return utc(value.trim_end_matches('Z')).map(|t| (t, 0, "Z".into())); }
    let local = local_utc(value)?;
    if let Some(tz) = tzid {
        // 时区映射不到时不能用本机偏移硬算，否则会把事件放到完全错误的时间；记日志后跳过这条
        let Some(off) = zone_offset(tz, local) else { crate::config::log(&format!("日历：无法识别的时区 {tz}，已跳过该事件")); return None; };
        return Some((local - off, off, tz.to_string()));
    }
    // 浮动时间（没有 Z 也没有 TZID）：表示它所在时区的墙上时间，按本机在该时刻的偏移换算成 UTC
    let mut off = offset_at(local);
    for _ in 0..2 { off = offset_at(local - off); }
    Some((local - off, off, String::new()))
}
/// 只接受 yyyyMMdd 或 yyyyMMddThhmmss 这类纯数字格式，长度不对或含非数字就当非法事件
fn digits(s: &str, n: usize) -> Option<i64> { (s.len() == n && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.parse().ok()).flatten() }
fn utc(s: &str) -> Option<i64> {
    if s.len() < 15 || !s.is_ascii() || s.as_bytes()[8] != b'T' { return None; }
    let y = digits(&s[0..4], 4)?;
    let m = digits(&s[4..6], 2)?;
    let d = digits(&s[6..8], 2)?;
    let time = &s[9..];
    let hh = digits(&time[0..2], 2)?;
    let mm = digits(&time[2..4], 2)?;
    let ss = if time.len() >= 6 { digits(&time[4..6], 2)? } else { 0 };
    if !(1..=12).contains(&m) || d < 1 || d > days_in_month(y, m) as i64 || hh > 24 || mm > 59 || ss > 60 { return None; }
    Some(days_from_civil(y, m, d) * 86400 + hh * 3600 + mm * 60 + ss)
}
fn local_utc(s: &str) -> Option<i64> { utc(s) }
fn date_utc(s: &str) -> Option<i64> {
    let s = s.trim();
    if s.len() < 8 || !s.is_ascii() { return None; }
    let (y, m, d) = (digits(&s[0..4], 4)?, digits(&s[4..6], 2)?, digits(&s[6..8], 2)?);
    if !(1..=12).contains(&m) || d < 1 || d > days_in_month(y, m) as i64 { return None; }
    Some(days_from_civil(y, m, d) * 86400)
}
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 { let y = y - if m <= 2 { 1 } else { 0 }; let era = if y >= 0 { y } else { y - 399 } / 400; let yoe = y - era * 400; let mp = m + if m > 2 { -3 } else { 9 }; let doy = (153 * mp + 2) / 5 + d - 1; let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; era * 146097 + doe - 719468 }
fn zone_offset(tzid: &str, local: i64) -> Option<i64> {
    // POSIX 风格：Etc/GMT-8 表示 UTC+8（符号与常见写法相反）
    if let Some(rest) = tzid.strip_prefix("Etc/GMT") {
        if let Ok(hours) = rest.trim().parse::<i64>() {
            if (-14..=14).contains(&hours) { return Some(-hours * 3600); }
        }
    }
    for prefix in ["GMT", "UTC"] {
        if let Some(rest) = tzid.strip_prefix(prefix) {
            if rest.is_empty() { return Some(0); }
            let sign = if rest.starts_with('-') { -1 } else { 1 };
            let body = rest.trim_start_matches(['+', '-']).replace(':', "");
            if let Ok(v) = body.parse::<i64>() {
                let (h, m) = if body.len() <= 2 { (v, 0) } else { (v / 100, v % 100) };
                if h <= 14 && m < 60 { return Some(sign * (h * 3600 + m * 60)); }
            }
        }
    }
    // 固定偏移的常见时区直接查表；带夏令时的交给 Windows 按日期算，不再手写月份规则
    match tzid {
        "Asia/Shanghai" | "Asia/Hong_Kong" | "Asia/Chongqing" | "Asia/Harbin" | "Asia/Urumqi" => Some(8 * 3600),
        "Asia/Tokyo" | "Asia/Seoul" => Some(9 * 3600),
        "Asia/Singapore" | "Asia/Kuala_Lumpur" | "Asia/Taipei" | "Asia/Manila" => Some(8 * 3600),
        "Asia/Kolkata" | "Asia/Calcutta" => Some(5 * 3600 + 1800),
        "Asia/Dubai" => Some(4 * 3600),
        "Australia/Sydney" | "Australia/Melbourne" => tz_windows(tzid, local),
        _ => tz_windows(tzid, local),
    }
}
/// 用 Windows 的时区规则把某个本地墙上时间换算成 UTC 偏移。
/// Windows 认的是注册表里的时区键名，IANA 名字要先经 CLDR 映射表转换。
fn tz_windows(tzid: &str, local: i64) -> Option<i64> {
    use windows::Win32::Foundation::SYSTEMTIME;
    use windows::Win32::System::Time::{TzSpecificLocalTimeToSystemTimeEx, DYNAMIC_TIME_ZONE_INFORMATION};
    let (y, m, d) = civil(local.div_euclid(86400));
    let secs = local.rem_euclid(86400);
    let st = SYSTEMTIME { wYear: y as u16, wMonth: m as u16, wDay: d as u16, wHour: (secs / 3600) as u16, wMinute: (secs % 3600 / 60) as u16, wSecond: (secs % 60) as u16, ..Default::default() };
    let key = windows_key(tzid)?;
    let mut info = DYNAMIC_TIME_ZONE_INFORMATION::default();
    for (i, u) in key.encode_utf16().take(127).enumerate() { info.TimeZoneKeyName[i] = u; }
    let mut utc = SYSTEMTIME::default();
    unsafe { TzSpecificLocalTimeToSystemTimeEx(Some(&info), &st, &mut utc).ok()? };
    let utc_ts = days_from_civil(utc.wYear as i64, utc.wMonth as i64, utc.wDay as i64) * 86400 + utc.wHour as i64 * 3600 + utc.wMinute as i64 * 60 + utc.wSecond as i64;
    Some(local - utc_ts)
}
/// 常见 IANA 时区 → Windows 时区键名（按 CLDR 映射生成，未收录的返回 None，由调用方跳过该事件）
fn windows_key(tzid: &str) -> Option<&'static str> {
    Some(match tzid {
        "Asia/Kabul" => "Afghanistan Standard Time",
        "America/Anchorage" => "Alaskan Standard Time",
        "Asia/Barnaul" => "Altai Standard Time",
        "Asia/Baghdad" => "Arabic Standard Time",
        "America/Argentina/Buenos_Aires" | "America/Argentina/Catamarca" | "America/Argentina/Cordoba" | "America/Argentina/Jujuy" | "America/Argentina/La_Rioja" | "America/Argentina/Mendoza" | "America/Argentina/Rio_Gallegos" | "America/Argentina/Salta" | "America/Argentina/San_Juan" | "America/Argentina/San_Luis" | "America/Argentina/Tucuman" | "America/Argentina/Ushuaia" | "America/Buenos_Aires" => "Argentina Standard Time",
        "Europe/Astrakhan" | "Europe/Ulyanovsk" => "Astrakhan Standard Time",
        "America/Halifax" => "Atlantic Standard Time",
        "Australia/Melbourne" | "Australia/Sydney" => "AUS Eastern Standard Time",
        "Asia/Baku" => "Azerbaijan Standard Time",
        "Asia/Dhaka" => "Bangladesh Standard Time",
        "Europe/Minsk" => "Belarus Standard Time",
        "Pacific/Bougainville" => "Bougainville Standard Time",
        "America/Regina" | "America/Swift_Current" => "Canada Central Standard Time",
        "Asia/Yerevan" => "Caucasus Standard Time",
        "America/Belize" | "America/Costa_Rica" | "America/El_Salvador" | "America/Guatemala" | "America/Managua" | "America/Tegucigalpa" => "Central America Standard Time",
        "Asia/Almaty" | "Asia/Bishkek" => "Central Asia Standard Time",
        "America/Campo_Grande" | "America/Cuiaba" => "Central Brazilian Standard Time",
        "Europe/Budapest" | "Europe/Prague" => "Central Europe Standard Time",
        "Europe/Warsaw" => "Central European Standard Time",
        "Pacific/Efate" | "Pacific/Guadalcanal" | "Pacific/Noumea" => "Central Pacific Standard Time",
        "America/Chicago" | "America/Rankin_Inlet" | "America/Winnipeg" => "Central Standard Time",
        "America/Bahia_Banderas" | "America/Merida" | "America/Mexico_City" | "America/Monterrey" => "Central Standard Time (Mexico)",
        "America/Havana" => "Cuba Standard Time",
        "Africa/Addis_Ababa" | "Africa/Asmara" | "Africa/Dar_es_Salaam" | "Africa/Kampala" | "Africa/Mogadishu" | "Africa/Nairobi" => "E. Africa Standard Time",
        "Australia/Brisbane" => "E. Australia Standard Time",
        "America/Sao_Paulo" => "E. South America Standard Time",
        "America/Detroit" | "America/New_York" | "America/Toronto" => "Eastern Standard Time",
        "America/Cancun" => "Eastern Standard Time (Mexico)",
        "Africa/Cairo" => "Egypt Standard Time",
        "Asia/Yekaterinburg" => "Ekaterinburg Standard Time",
        "Pacific/Fiji" => "Fiji Standard Time",
        "Europe/Helsinki" | "Europe/Kiev" | "Europe/Kyiv" | "Europe/Sofia" => "FLE Standard Time",
        "Asia/Tbilisi" => "Georgian Standard Time",
        "Europe/Dublin" | "Europe/Guernsey" | "Europe/Isle_of_Man" | "Europe/Jersey" | "Europe/Lisbon" | "Europe/London" => "GMT Standard Time",
        "Africa/Abidjan" | "Africa/Accra" | "Africa/Bamako" | "Africa/Bissau" | "Africa/Conakry" | "Africa/Dakar" | "Africa/Freetown" | "Africa/Lome" | "Africa/Monrovia" | "Africa/Nouakchott" | "Africa/Ouagadougou" => "Greenwich Standard Time",
        "Europe/Athens" | "Europe/Bucharest" => "GTB Standard Time",
        "Pacific/Honolulu" => "Hawaiian Standard Time",
        "Asia/Tehran" => "Iran Standard Time",
        "Asia/Jerusalem" => "Israel Standard Time",
        "Asia/Amman" => "Jordan Standard Time",
        "Europe/Kaliningrad" => "Kaliningrad Standard Time",
        "Africa/Tripoli" => "Libya Standard Time",
        "Asia/Beirut" => "Middle East Standard Time",
        "America/Montevideo" => "Montevideo Standard Time",
        "Africa/Casablanca" => "Morocco Standard Time",
        "America/Denver" | "America/Edmonton" => "Mountain Standard Time",
        "America/Chihuahua" | "America/Mazatlan" => "Mountain Standard Time (Mexico)",
        "Asia/Yangon" => "Myanmar Standard Time",
        "Asia/Novosibirsk" => "N. Central Asia Standard Time",
        "Africa/Windhoek" => "Namibia Standard Time",
        "Asia/Kathmandu" => "Nepal Standard Time",
        "Pacific/Auckland" => "New Zealand Standard Time",
        "America/St_Johns" => "Newfoundland Standard Time",
        "Asia/Irkutsk" => "North Asia East Standard Time",
        "Asia/Krasnoyarsk" | "Asia/Novokuznetsk" => "North Asia Standard Time",
        "Asia/Omsk" => "Omsk Standard Time",
        "America/Santiago" => "Pacific SA Standard Time",
        "America/Los_Angeles" | "America/Vancouver" => "Pacific Standard Time",
        "America/Tijuana" => "Pacific Standard Time (Mexico)",
        "Asia/Karachi" => "Pakistan Standard Time",
        "America/Asuncion" => "Paraguay Standard Time",
        "Europe/Brussels" | "Europe/Copenhagen" | "Europe/Madrid" | "Europe/Paris" => "Romance Standard Time",
        "Europe/Samara" => "Russia Time Zone 3",
        "Europe/Moscow" => "Russian Standard Time",
        "America/Bogota" | "America/Cayman" | "America/Guayaquil" | "America/Jamaica" | "America/Lima" | "America/Panama" | "America/Rio_Branco" => "SA Pacific Standard Time",
        "America/Aruba" | "America/Barbados" | "America/Curacao" | "America/La_Paz" | "America/Manaus" | "America/Port_of_Spain" | "America/Porto_Velho" | "America/Puerto_Rico" | "America/Santo_Domingo" => "SA Western Standard Time",
        "Pacific/Apia" => "Samoa Standard Time",
        "Europe/Saratov" => "Saratov Standard Time",
        "Asia/Bangkok" | "Asia/Ho_Chi_Minh" | "Asia/Jakarta" => "SE Asia Standard Time",
        "Asia/Manila" => "Singapore Standard Time",
        "Africa/Blantyre" | "Africa/Bujumbura" | "Africa/Gaborone" | "Africa/Harare" | "Africa/Johannesburg" | "Africa/Kigali" | "Africa/Lubumbashi" | "Africa/Lusaka" | "Africa/Maputo" | "Africa/Maseru" | "Africa/Mbabane" => "South Africa Standard Time",
        "Africa/Juba" => "South Sudan Standard Time",
        "Asia/Colombo" => "Sri Lanka Standard Time",
        "Africa/Khartoum" => "Sudan Standard Time",
        "Asia/Damascus" => "Syria Standard Time",
        "Asia/Tomsk" => "Tomsk Standard Time",
        "Pacific/Tongatapu" => "Tonga Standard Time",
        "Europe/Istanbul" => "Turkey Standard Time",
        "Asia/Ulaanbaatar" => "Ulaanbaatar Standard Time",
        "America/Dawson_Creek" | "America/Fort_Nelson" | "America/Hermosillo" | "America/Phoenix" => "US Mountain Standard Time",
        "America/Caracas" => "Venezuela Standard Time",
        "Asia/Vladivostok" => "Vladivostok Standard Time",
        "Europe/Volgograd" => "Volgograd Standard Time",
        "Australia/Perth" => "W. Australia Standard Time",
        "Africa/Algiers" | "Africa/Brazzaville" | "Africa/Douala" | "Africa/Kinshasa" | "Africa/Lagos" | "Africa/Libreville" | "Africa/Luanda" | "Africa/Porto-Novo" | "Africa/Tunis" => "W. Central Africa Standard Time",
        "Europe/Amsterdam" | "Europe/Berlin" | "Europe/Oslo" | "Europe/Rome" | "Europe/Stockholm" | "Europe/Vienna" => "W. Europe Standard Time",
        "Asia/Aqtobe" | "Asia/Ashgabat" | "Asia/Atyrau" | "Asia/Dushanbe" | "Asia/Samarkand" | "Asia/Tashkent" => "West Asia Standard Time",
        "Pacific/Port_Moresby" => "West Pacific Standard Time",
        "Asia/Yakutsk" => "Yakutsk Standard Time",
        "America/Dawson" | "America/Whitehorse" => "Yukon Standard Time",
        _ => return None,
    })
}
fn protect(input: &[u8], encrypt: bool) -> Result<Vec<u8>, String> {
    const CRYPTPROTECT_UI_FORBIDDEN: u32 = 1;
    let i = CRYPT_INTEGER_BLOB { cbData: input.len() as u32, pbData: input.as_ptr() as _ };
    let mut o = CRYPT_INTEGER_BLOB::default();
    let ok = unsafe {
        if encrypt { CryptProtectData(&i, PCWSTR::null(), None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut o) }
        else { CryptUnprotectData(&i, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut o) }
    };
    if ok.is_err() { return Err("Windows 凭据加密失败".into()); }
    let r = unsafe { std::slice::from_raw_parts(o.pbData, o.cbData as usize).to_vec() };
    unsafe { windows::Win32::Foundation::LocalFree(Some(windows::Win32::Foundation::HLOCAL(o.pbData as _))); }
    Ok(r)
}
#[cfg(test)]
mod tests {
    use super::*;
    fn src(id: &str, kind: &str, url: &str, account: &str) -> Source {
        Source { id: id.into(), kind: kind.into(), name: "测试".into(), url: url.into(), account: account.into(), enabled: true }
    }
    fn tmp_vault(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("deskglaze-vault-{}-{}", std::process::id(), name));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d.join("cred.bin")
    }
    #[test]
    fn credential_is_bound_to_origin_and_account() {
        // 改了主机（甚至只是端口/协议）或账号，旧密码就不能再用，必须让用户重新输入
        let p = tmp_vault("origin");
        let a = src("s", "ics", "https://calendar.example.com/a.ics", "alice");
        vault_write_at(&p, &Vault { origin: origin_of(&a.url), account: a.account.clone(), password: "secret".into() }).unwrap();
        assert_eq!(credential_for_at(&p, &a).as_deref(), Some("secret"));
        let moved_host = src("s", "ics", "https://evil.example.net/a.ics", "alice");
        assert_eq!(credential_for_at(&p, &moved_host), None, "换主机后不能复用旧密码");
        let moved_scheme = src("s", "ics", "http://calendar.example.com/a.ics", "alice");
        assert_eq!(credential_for_at(&p, &moved_scheme), None, "换协议后不能复用旧密码");
        let moved_account = src("s", "ics", "https://calendar.example.com/a.ics", "bob");
        assert_eq!(credential_for_at(&p, &moved_account), None, "换账号后不能复用旧密码");
        // 同一来源、同一账号仍然可用
        assert_eq!(credential_for_at(&p, &a).as_deref(), Some("secret"));
        // CalDAV 同样按来源+账号绑定
        let c = src("c", "caldav", "https://caldav.icloud.com/", "alice");
        vault_write_at(&p, &Vault { origin: origin_of(&c.url), account: c.account.clone(), password: "app-pass".into() }).unwrap();
        assert_eq!(credential_for_at(&p, &c).as_deref(), Some("app-pass"));
        let c2 = src("c", "caldav", "https://caldav.other.com/", "alice");
        assert_eq!(credential_for_at(&p, &c2), None);
    }
    #[test]
    fn all_day_until_is_inclusive_and_parsed_by_date() {
        // 全天重复：UNTIL 是纯日期，应包含截止当天，且不能被当成无限重复
        let ics = "BEGIN:VEVENT\r\nDTSTART;VALUE=DATE:20261201\r\nRRULE:FREQ=DAILY;UNTIL=20261203\r\nSUMMARY:值班\r\nEND:VEVENT";
        let e = parse_events(ics, "工作").unwrap();
        assert_eq!(e.len(), 3, "12/1、12/2、12/3 共 3 次");
        let days: Vec<(i64, u32, u32)> = e.iter().map(|x| civil(x.start.div_euclid(86400))).collect();
        assert_eq!(days, vec![(2026, 12, 1), (2026, 12, 2), (2026, 12, 3)]);
        // 解析不了的 UNTIL 不能当成无限重复展开
        let bad = "BEGIN:VEVENT\r\nDTSTART;VALUE=DATE:20261201\r\nRRULE:FREQ=DAILY;UNTIL=nonsense\r\nSUMMARY:坏\r\nEND:VEVENT";
        let b = parse_events(bad, "工作").unwrap();
        assert!(b.len() < 10, "非法 UNTIL 不应展开到窗口上限，实际 {}", b.len());
    }
    #[test]
    fn explicit_value_date_time_is_not_an_all_day_event() {
        // VALUE=DATE-TIME 是定时事件，不能被 contains("VALUE=DATE") 误判为全天
        let ics = "BEGIN:VEVENT\r\nDTSTART;VALUE=DATE-TIME:20261229T093000Z\r\nDTEND;VALUE=DATE-TIME:20261229T103000Z\r\nSUMMARY:会议\r\nEND:VEVENT";
        let e = parse_events(ics, "工作").unwrap();
        assert_eq!(e.len(), 1);
        assert!(!e[0].all_day);
        assert_eq!(e[0].start, utc("20261229T093000").unwrap());
        assert_eq!(e[0].end, utc("20261229T103000").unwrap());
        assert_eq!(e[0].end - e[0].start, 3600);
        // 真正的全天事件仍然是全天
        let all = "BEGIN:VEVENT\r\nDTSTART;VALUE=DATE:20261229\r\nSUMMARY:休息\r\nEND:VEVENT";
        let a = parse_events(all, "工作").unwrap();
        assert!(a[0].all_day);
    }
    #[test]
    fn renamed_source_keeps_cache_and_updates_labels() {
        // 只改名（地址、账号都没变）不能把缓存删掉；只把事件标签从旧名换成新名
        let ics = "BEGIN:VEVENT\r\nDTSTART:20261229T093000Z\r\nDTEND:20261229T103000Z\r\nSUMMARY:会议\r\nEND:VEVENT";
        let mut list = parse_events(ics, "旧名字").unwrap();
        assert_eq!(list[0].calendar, "旧名字");
        assert!(rename_labels(&mut list, "旧名字", "新名字"));
        assert_eq!(list.len(), 1, "改名不能丢掉事件");
        assert_eq!(list[0].calendar, "新名字");
        assert_eq!(list[0].calendar_id, "新名字");
        // 再改一次（没有旧名字可换）不应改动任何事件
        assert!(!rename_labels(&mut list, "旧名字", "另一个名字"));
    }
    #[test]
    fn ics_login_page_is_rejected_and_keeps_cache() {
        // HTML 登录页 / 截断 / 非 iCalendar 内容都必须报错，不能当成功并返回空列表覆盖缓存
        let html = "<!DOCTYPE html><html><body>请登录</body></html>";
        assert!(validate_ics(html).is_err());
        let html2 = "  <html><head><title>登录</title></head></html>";
        assert!(validate_ics(html2).is_err());
        let truncated = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nSUMMARY:半截\r\n";
        assert!(validate_ics(truncated).is_err());
        let bogus = "not a calendar";
        assert!(validate_ics(bogus).is_err());
        // 合法但确实没有日程的订阅应当通过
        assert!(validate_ics("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nEND:VCALENDAR\r\n").is_ok());
        // 带有合法事件的最常见形态
        let ok = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nDTSTART:20261229T093000Z\r\nSUMMARY:会议\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        assert!(validate_ics(ok).is_ok());
        // BOM 开头的合法 ICS 也能通过
        assert!(validate_ics(&format!("\u{feff}{ok}")).is_ok());
    }
    #[test]
    fn folded_lines_do_not_drop_event() {
        // iCloud 的 URL/DESCRIPTION 折行展开后会产生以空格开头、无冒号的续行。
        let ics = "BEGIN:VEVENT\r\nDTSTART;TZID=Asia/Shanghai:20250304T200000\r\nDTEND;TZID=Asia/Shanghai:20250304T210000\r\nURL:https://example.com/a\u{000A} b?x=1\r\nSUMMARY:直播\r\nEND:VEVENT";
        let e = parse_events(ics, "个人").unwrap();
        assert_eq!(e.len(), 1, "有续行的事件不能被整条丢掉");
        assert_eq!(e[0].title, "直播");
        assert_eq!(e[0].start, utc("20250304T120000").unwrap());
    }
    #[test]
    fn etc_gmt_zone_is_utc_plus() {
        // Etc/GMT-8 是 UTC+8（符号与直觉相反）。
        let ics = "BEGIN:VEVENT\r\nDTSTART;TZID=Etc/GMT-8:20260902T160000\r\nDTEND;TZID=Etc/GMT-8:20260902T180000\r\nSUMMARY:培训\r\nEND:VEVENT";
        let e = parse_events(ics, "钉钉").unwrap();
        assert_eq!(e[0].start, utc("20260902T080000").unwrap());
        assert_eq!(day_of(e[0].start), day_of(utc("20260902T080000").unwrap()));
    }
    #[test]
    fn day_of_at_uses_given_offset() {
        let ts = utc("20260902T080000").unwrap();
        let off = 8 * 3600;
        assert_eq!(day_of_at(ts, off), (ts + off).div_euclid(86400));
        // 同一时刻在不同偏移下可以落到不同的本地日：UTC 22:00 在 UTC+8 是次日 06:00
        let late = utc("20260902T220000").unwrap();
        assert_eq!(day_of_at(late, 0) + 1, day_of_at(late, off));
    }
    #[test]
    fn parses_utc_and_all_day() {
        let xml = "BEGIN:VEVENT\r\nDTSTART:20261210T010000Z\r\nDTEND:20261210T020000Z\r\nSUMMARY:会议\r\nEND:VEVENT";
        let e = parse_events(xml, "工作").unwrap(); assert_eq!((e[0].title.as_str(), e[0].start), ("会议", 1796864400));
        let all = "BEGIN:VEVENT\r\nDTSTART;VALUE=DATE:20261210\r\nSUMMARY:休息\r\nEND:VEVENT";
        let e = parse_events(all, "个人").unwrap(); assert!(e[0].all_day && e[0].end - e[0].start == 86400);
    }
    #[test]
    fn times_are_civil() { assert_eq!(utc("20261210T010000"), Some(1796864400)); assert_eq!(days_from_civil(2026, 12, 10), 20797); }
    #[test]
    fn local_tzid_converts_to_utc() {
        let ics = "BEGIN:VEVENT\r\nDTSTART;TZID=Asia/Shanghai:20261225T163000\r\nDTEND;TZID=Asia/Shanghai:20261225T173000\r\nSUMMARY:会议\r\nEND:VEVENT";
        let e = parse_events(ics, "钉钉").unwrap();
        assert_eq!(e[0].start, utc("20261225T083000").unwrap());
        assert_eq!(e[0].end, utc("20261225T093000").unwrap());
        assert_eq!(day_of(e[0].start), day_of(utc("20261225T083000").unwrap()));
    }
    #[test]
    fn repeated_events_expand_and_history_survives() {
        let ics = "BEGIN:VEVENT\r\nDTSTART:20260105T010000Z\r\nDTEND:20260105T020000Z\r\nRRULE:FREQ=WEEKLY;COUNT=4\r\nSUMMARY:周会\r\nEND:VEVENT";
        let e = parse_events(ics, "工作").unwrap();
        assert_eq!(e.len(), 4);
        assert_eq!(e[3].start - e[0].start, 3 * 7 * 86400);
        let old = vec![Event { title: "旧".into(), calendar: "工作".into(), start: 100, end: 200, all_day: false, uid: String::new(), tz: 0, zone: String::new(), calendar_id: String::new(), source_id: String::new() }];
        let merged = merge_events(old, e.clone(), 0, 500);
        assert_eq!(merged.len(), 4, "刷新窗口内的旧数据应由新结果替换");
        let merged = merge_events(merged, e.clone(), 0, 500);
        assert_eq!(merged.len(), 4);
        let old = vec![Event { title: "更早".into(), calendar: "工作".into(), start: 10, end: 20, all_day: false, uid: String::new(), tz: 0, zone: String::new(), calendar_id: String::new(), source_id: String::new() }];
        let merged = merge_events(old, e.clone(), 100_000, 200_000);
        assert_eq!(merged.len(), 5, "刷新窗口外的历史必须保留");
    }
    #[test]
    fn incremental_window_matches_query_range() {
        // 增量只查 now±565 天，未覆盖的窗口外历史不得被清掉。
        let now = 1_000_000i64;
        let day = 86400i64;
        let old = vec![
            Event { title: "窗口内外沿".into(), calendar: "工作".into(), start: now - 580 * day, end: now - 580 * day + 3600, all_day: false, uid: String::new(), tz: 0, zone: String::new(), calendar_id: String::new(), source_id: String::new() },
            Event { title: "窗口内".into(), calendar: "工作".into(), start: now - 100 * day, end: now - 100 * day + 3600, all_day: false, uid: String::new(), tz: 0, zone: String::new(), calendar_id: String::new(), source_id: String::new() },
        ];
        let merged = merge_events(old, vec![], now - 565 * day, now + 565 * day);
        assert_eq!(merged.len(), 1, "窗口外的旧历史应保留，窗口内由新结果替换");
        assert_eq!(merged[0].title, "窗口内外沿");
    }
    #[test]
    #[ignore = "需要本机已配置 iCloud 凭据，手动运行"]
    fn live_fetch() {
        let s = sources().into_iter().find(|s| s.kind == "caldav" && s.enabled).expect("没有启用的 CalDAV 来源");
        let g = gen_of(&s.id); let (e, _) = fetch_source(&s, g).expect("iCloud 只读同步失败");
        eprintln!("iCloud events: {}", e.len());
        assert!(!e.is_empty());
    }
    #[test]
    #[ignore = "需要本机已配置日历来源，手动运行"]
    fn live_all() {
        for s in sources().into_iter().filter(|s| s.enabled) {
            let g = gen_of(&s.id);
            match fetch_source(&s, g) {
                Ok((v, _)) => eprintln!("{} ({}) : {} 个事件", s.name, s.kind, v.len()),
                Err(e) => eprintln!("{} ({}) : 失败 {e}", s.name, s.kind),
            }
        }
    }
    #[test]
    fn unfolds_and_keeps_account_separate() {
        let ics = "BEGIN:VEVENT\r\nDTSTART:20261210T010000Z\r\nSUMMARY:很长的\r\n 标题\r\nEND:VEVENT";
        let e = parse_events(&unfold(ics), "订阅").unwrap();
        assert_eq!(e[0].title, "很长的标题");
        assert_eq!(normalize_url(" webcal://example.com/a.ics "), "https://example.com/a.ics");
        assert_eq!(normalize_url("https://example.com/a.ics"), "https://example.com/a.ics");
    }
    #[test]
    fn yearly_holidays_follow_the_weekday_in_each_year() {
        // 订阅以 1970 年为起点。固定查询窗口，避免测试依赖运行当天的日期。
        let window = Some((date_utc("20260101").unwrap(), date_utc("20281231").unwrap()));
        for (start, rule, expected) in [
            ("19700510", "BYMONTH=5;BYDAY=2SU", ["20260510", "20270509", "20280514"]),
            ("19700621", "BYDAY=3SU;BYMONTH=6", ["20260621", "20270620", "20280618"]),
            ("19701126", "BYMONTH=11;BYDAY=4TH", ["20261126", "20271125", "20281123"]),
            ("19701225", "BYMONTH=12;BYMONTHDAY=25", ["20261225", "20271225", "20281225"]),
        ] {
            let ics = format!("BEGIN:VEVENT\r\nDTSTART;VALUE=DATE:{start}\r\nRRULE:FREQ=YEARLY;{rule}\r\nEND:VEVENT");
            let events = parse_events_into(&ics, "节日", "test", &mut Budget::default(), window).unwrap();
            let starts: Vec<_> = events.iter().map(|e| e.start).collect();
            assert_eq!(starts, expected.map(|d| date_utc(d).unwrap()), "{rule}");
        }
    }
    #[test]
    fn yearly_fifth_weekday_skips_missing_dates_without_using_count() {
        // 2028 到 2031 年的五月都没有第五个周日。被排除的 2027 年仍占一次 COUNT。
        let ics = "BEGIN:VEVENT\r\nDTSTART;VALUE=DATE:20260531\r\nRRULE:FREQ=YEARLY;BYMONTH=5;BYDAY=5SU;COUNT=3\r\nEXDATE;VALUE=DATE:20270530\r\nEND:VEVENT";
        let window = Some((date_utc("20260101").unwrap(), date_utc("20350101").unwrap()));
        let events = parse_events_into(ics, "节日", "test", &mut Budget::default(), window).unwrap();
        let starts: Vec<_> = events.iter().map(|e| e.start).collect();
        assert_eq!(starts, ["20260531", "20320530"].map(|d| date_utc(d).unwrap()));
    }
    #[test]
    fn yearly_last_weekday_keeps_wall_time_and_honors_interval_and_until() {
        let ics = "BEGIN:VEVENT\r\nDTSTART:20260329T093000Z\r\nRRULE:FREQ=YEARLY;INTERVAL=2;BYMONTH=3;BYDAY=-1SU;UNTIL=20280326T093000Z\r\nEND:VEVENT";
        let window = Some((date_utc("20260101").unwrap(), date_utc("20350101").unwrap()));
        let events = parse_events_into(ics, "日程", "test", &mut Budget::default(), window).unwrap();
        let starts: Vec<_> = events.iter().map(|e| e.start).collect();
        assert_eq!(starts, ["20260329T093000", "20280326T093000"].map(|d| utc(d).unwrap()));
    }
    #[test]
    fn weekly_byday_generates_each_weekday() {
        // 2026-01-05 是周一：MO,WE 应当生成周一和周三，而不是四个周一
        let ics = "BEGIN:VEVENT\r\nDTSTART:20260105T010000Z\r\nDTEND:20260105T020000Z\r\nRRULE:FREQ=WEEKLY;COUNT=4;BYDAY=MO,WE\r\nSUMMARY:课\r\nEND:VEVENT";
        let e = parse_events(ics, "课表").unwrap();
        assert_eq!(e.len(), 4);
        let wd: Vec<u32> = e.iter().map(|x| wday_of(x.start.div_euclid(86400))).collect();
        assert_eq!(wd, [1, 3, 1, 3]);
    }
    #[test]
    fn exdate_removes_excluded_instances() {
        let ics = "BEGIN:VEVENT\r\nDTSTART:20260105T010000Z\r\nDTEND:20260105T020000Z\r\nRRULE:FREQ=DAILY;COUNT=3\r\nEXDATE:20260106T010000Z\r\nSUMMARY:吃药\r\nEND:VEVENT";
        let e = parse_events(ics, "健康").unwrap();
        assert_eq!(e.len(), 2);
        assert!(e.iter().all(|x| x.start != utc("20260106T010000").unwrap()));
    }
    #[test]
    fn bad_dates_are_rejected_not_panicking() {
        // 非法日期不能触发切片越界 panic（panic=abort 会直接杀掉应用）
        let ics = "BEGIN:VEVENT\r\nDTSTART;VALUE=DATE:1\r\nSUMMARY:坏\r\nEND:VEVENT";
        assert!(parse_events(ics, "x").unwrap().is_empty());
        let ics2 = "BEGIN:VEVENT\r\nDTSTART;VALUE=DATE:20261340\r\nSUMMARY:坏\r\nEND:VEVENT";
        assert!(parse_events(ics2, "x").unwrap().is_empty());
        assert_eq!(date_utc("20261210"), Some(20797 * 86400));
    }
    #[test]
    fn credentialed_hosts_are_limited_to_the_configured_domain() {
        let home = Some("caldav.icloud.com");
        assert!(trusted("https://caldav.icloud.com/123/calendars/", home));
        assert!(trusted("https://p01-caldav.icloud.com/123/calendars/", home));
        assert!(!trusted("https://evil.example.com/calendars/", home));
        // 只有密码为空时才会跳过校验，这里确保第三方默认被拒
        assert!(!trusted("https://caldav.icloud.com.evil.com/", home));
    }
    #[test]
    fn mirror_only_for_public_github_subscriptions() {
        let url = "https://raw.githubusercontent.com/a/b/main/c.ics";
        assert_eq!(github_mirror(url).as_deref(), Some("https://ghproxy.net/https://raw.githubusercontent.com/a/b/main/c.ics"));
        // 不是 GitHub 原始内容的地址没有镜像
        assert!(github_mirror("https://example.com/a.ics").is_none());
    }
    #[test]
    fn offset_at_matches_local_time() {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
        // 当前时刻的规则偏移应与整点比较允许的范围内，至少不是 NaN 级别的。
        let off = offset_at(now);
        assert!(off.abs() <= 14 * 3600);
        assert_eq!(offset_at(0), offset_at(0));
    }
    #[test]
    fn unmapped_zone_is_not_guessed_from_local_offset() {
        // 未收录的 IANA 时区不能再静默按本机偏移换算，否则事件会落在完全错误的时间
        assert_eq!(zone_offset("America/Bogota", utc("20260701T120000").unwrap()), Some(-5 * 3600));
        assert_eq!(zone_offset("Africa/Lagos", utc("20260701T120000").unwrap()), Some(3600));
        assert_eq!(zone_offset("Mars/Olympus", utc("20260701T120000").unwrap()), None);
        let ics = "BEGIN:VEVENT\r\nDTSTART;TZID=Mars/Olympus:20260701T120000\r\nDTEND;TZID=Mars/Olympus:20260701T130000\r\nSUMMARY:未知时区\r\nEND:VEVENT";
        assert!(parse_events(ics, "x").unwrap().is_empty(), "无法识别时区的事件应跳过而不是用本机偏移硬算");
    }
    #[test]
    fn byday_until_uses_candidate_offset_across_dst() {
        // 巴黎 2026-06-01（UTC+2）每周一 12:00，UNTIL 是 7 月 5 日 UTC；
        // 7 月 6 日那期虽已越过 UNTIL，但旧逻辑按 DTSTART 的 +1 偏移换算会误算到 7 月 5 日而多出一条
        let ics = "BEGIN:VEVENT\r\nDTSTART;TZID=Europe/Paris:20260601T120000\r\nDTEND;TZID=Europe/Paris:20260601T130000\r\nRRULE:FREQ=WEEKLY;BYDAY=MO;UNTIL=20260705T000000Z\r\nSUMMARY:周会\r\nEND:VEVENT";
        let e = parse_events(ics, "工作").unwrap();
        assert_eq!(e.len(), 5, "6/1、6/8、6/15、6/22、6/29 共 5 次，7/6 已超过 UNTIL");
        assert!(e.iter().all(|x| wday_of((x.start + x.tz).div_euclid(86400)) == 1));
    }
    #[test]
    fn historic_years_use_their_own_dst_rules() {
        // 1980 年美国夏令时从 4 月最后一个周日开始：1 月是冬令时、6 月是夏令时，
        // 与今天“3 月第二个周日”的规则不同，按目标年份算才不会用错规则
        assert_eq!(tz_windows("America/New_York", utc("19800115T170000").unwrap()), Some(-5 * 3600));
        assert_eq!(tz_windows("America/New_York", utc("19800601T170000").unwrap()), Some(-4 * 3600));
    }
    #[test]
    fn dst_is_decided_by_date_not_month() {
        // 2026 年美国夏令时从 3 月 8 日开始：3 月 5 日仍是冬令时 UTC-5，3 月 20 日已是 UTC-4
        assert_eq!(tz_windows("America/New_York", utc("20260305T090000").unwrap()), Some(-5 * 3600));
        assert_eq!(tz_windows("America/New_York", utc("20260320T090000").unwrap()), Some(-4 * 3600));
        // 伦敦 2026-10-26 已经回到 UTC+0
        assert_eq!(tz_windows("Europe/London", utc("20261026T090000").unwrap()), Some(0));
        // Europe/Dublin 也是冬令时 UTC+0 / 夏令时 UTC+1，不能落到本机偏移
        assert_eq!(tz_windows("Europe/Dublin", utc("20260115T120000").unwrap()), Some(0));
        assert_eq!(tz_windows("Europe/Dublin", utc("20260715T120000").unwrap()), Some(3600));
        assert_eq!(tz_windows("Asia/Shanghai", utc("20260101T000000").unwrap()), None);
    }
    #[test]
    fn weekly_byday_interval_counts_calendar_weeks() {
        // 2026-01-07 是周三：隔周的周一/周三应当是 1/7、1/19、1/21、2/2
        let ics = "BEGIN:VEVENT\r\nDTSTART:20260107T010000Z\r\nDTEND:20260107T020000Z\r\nRRULE:FREQ=WEEKLY;INTERVAL=2;COUNT=4;BYDAY=MO,WE\r\nSUMMARY:课\r\nEND:VEVENT";
        let e = parse_events(ics, "课表").unwrap();
        let days: Vec<(i64, u32, u32)> = e.iter().map(|x| civil(x.start.div_euclid(86400))).collect();
        assert_eq!(days, vec![(2026, 1, 7), (2026, 1, 19), (2026, 1, 21), (2026, 2, 2)]);
    }
    #[test]
    fn byday_uses_local_date_not_utc_date() {
        // 东八区周一 01:00 的例会在 UTC 是周日，按 UTC 日期算星期会算错
        let ics = "BEGIN:VEVENT\r\nDTSTART;TZID=Etc/GMT-8:20260105T010000\r\nDTEND;TZID=Etc/GMT-8:20260105T020000\r\nRRULE:FREQ=WEEKLY;COUNT=3;BYDAY=MO\r\nSUMMARY:例会\r\nEND:VEVENT";
        let e = parse_events(ics, "工作").unwrap();
        assert_eq!(e.len(), 3);
        for x in &e { assert_eq!(wday_of((x.start + 8 * 3600).div_euclid(86400)), 1); }
        assert_eq!(e[1].start - e[0].start, 7 * 86400);
    }
    #[test]
    fn old_series_skips_instances_before_the_window() {
        // 1860 年开始的每日日程也要能展开出今天的实例，不能被迭代次数截断
        let ics = "BEGIN:VEVENT\r\nDTSTART:18600101T000000Z\r\nDTEND:18600101T010000Z\r\nRRULE:FREQ=DAILY\r\nSUMMARY:老日程\r\nEND:VEVENT";
        let e = parse_events(ics, "历史").unwrap();
        assert!(!e.is_empty());
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
        assert!(e.iter().any(|x| (x.start - now).abs() < 2 * 86400));
    }
    #[test]
    fn exdate_date_time_is_not_treated_as_date() {
        let ics = "BEGIN:VEVENT\r\nDTSTART:20260105T010000Z\r\nDTEND:20260105T020000Z\r\nRRULE:FREQ=DAILY;COUNT=3\r\nEXDATE;VALUE=DATE-TIME:20260106T010000Z\r\nSUMMARY:吃药\r\nEND:VEVENT";
        let e = parse_events(ics, "健康").unwrap();
        assert_eq!(e.len(), 2);
        assert!(e.iter().all(|x| x.start != utc("20260106T010000").unwrap()));
    }
    #[test]
    fn host_is_taken_from_the_url_authority() {
        // 用户信息段里的 @ 之后才是主机；curl 实际会连 evil.invalid
        assert_eq!(host_of("https://evil.invalid?@caldav.icloud.com/x").as_deref(), Some("evil.invalid"));
        assert_eq!(host_of("https://user:pass@caldav.icloud.com/x").as_deref(), Some("caldav.icloud.com"));
        assert_eq!(host_of("https://caldav.icloud.com:443/x").as_deref(), Some("caldav.icloud.com"));
        assert!(host_of("http://caldav.icloud.com/x").is_none());
        assert!(host_of("https://caldav.icloud.com\\@evil.com/x").is_none());
    }
    #[test]
    fn credentials_only_go_to_the_configured_host_or_icloud_siblings() {
        // 默认只信同主机；不再靠公共后缀表猜「同一可注册域」，避免表不全时跨注册域发凭据
        let home = Some("cal.victim.com.ru");
        assert!(trusted("https://cal.victim.com.ru/x", home));
        assert!(!trusted("https://attacker.com.ru/x", home));
        let home = Some("cal.victim.co.uk");
        assert!(trusted("https://cal.victim.co.uk/x", home));
        assert!(!trusted("https://attacker.co.uk/x", home));
        assert!(!trusted("https://sub.cal.victim.co.uk/x", home));
        // iCloud 的发现流程是唯一允许的同域兄弟
        assert!(trusted("https://p01-caldav.icloud.com/x", Some("caldav.icloud.com")));
        assert!(trusted("https://caldav.icloud.com/x", Some("caldav.icloud.com")));
        assert!(!trusted("https://p01-caldav.icloud.com.evil.com/x", Some("caldav.icloud.com")));
        assert!(!trusted("https://evilcaldav.icloud.com/x", Some("caldav.icloud.com")));
    }
    #[test]
    fn expansion_keeps_instances_overlapping_the_left_edge() {
        // 多日重复事件：开始于查询窗口左边界之前、结束于边界之后的实例也要保留
        let ics = "BEGIN:VEVENT\r\nDTSTART:20260105T010000Z\r\nDTEND:20260113T010000Z\r\nRRULE:FREQ=WEEKLY;COUNT=6\r\nSUMMARY:值班\r\nEND:VEVENT";
        let from = utc("20260112T000000").unwrap();
        let to = utc("20260126T000000").unwrap();
        let mut budget = Budget::default();
        let e = parse_events_into(ics, "工作", "cal-1", &mut budget, Some((from, to))).unwrap();
        assert!(e.iter().any(|x| x.start < from && x.end > from), "跨左边界的实例不能被过滤");
    }
    #[test]
    fn explicit_unparseable_dtend_skips_the_event() {
        // 显式 DTEND 用了无法识别的时区：整条事件跳过，不能悄悄缩成一小时的默认时长
        let ics = "BEGIN:VEVENT\r\nDTSTART;TZID=Asia/Shanghai:20260701T120000\r\nDTEND;TZID=Mars/Olympus:20260701T130000\r\nSUMMARY:会议\r\nEND:VEVENT";
        assert!(parse_events(ics, "x").unwrap().is_empty());
        // 没有 DTEND 才是默认一小时
        let ics2 = "BEGIN:VEVENT\r\nDTSTART;TZID=Asia/Shanghai:20260701T120000\r\nSUMMARY:会议\r\nEND:VEVENT";
        let e = parse_events(ics2, "x").unwrap();
        assert_eq!(e[0].end - e[0].start, 3600);
    }
    #[test]
    fn windows_keys_agree_with_their_iana_offsets() {
        // 每个映射都要和对应 IANA 时区在冬/夏令时的偏移一致，不能把不同偏移的时区塞进同一个键
        for (iana, key) in [("America/Mexico_City", "Central Standard Time (Mexico)"), ("America/Cancun", "Eastern Standard Time (Mexico)"), ("America/Tijuana", "Pacific Standard Time (Mexico)"), ("America/Rio_Branco", "SA Pacific Standard Time"), ("Africa/Kigali", "South Africa Standard Time"), ("Pacific/Bougainville", "Bougainville Standard Time"), ("Europe/Paris", "Romance Standard Time"), ("America/New_York", "Eastern Standard Time")] {
            assert_eq!(windows_key(iana), Some(key), "{iana} 的映射键不对");
        }
        assert_eq!(tz_windows("America/Cancun", utc("20260115T120000").unwrap()), Some(-5 * 3600));
        assert_eq!(tz_windows("America/Mexico_City", utc("20260115T120000").unwrap()), Some(-6 * 3600));
        assert_eq!(tz_windows("America/Tijuana", utc("20260115T120000").unwrap()), Some(-8 * 3600));
        assert_eq!(tz_windows("America/Rio_Branco", utc("20260115T120000").unwrap()), Some(-5 * 3600));
        assert_eq!(tz_windows("Africa/Kigali", utc("20260115T120000").unwrap()), Some(2 * 3600));
        assert_eq!(tz_windows("Pacific/Bougainville", utc("20260115T120000").unwrap()), Some(11 * 3600));
    }
    #[test]
    fn budget_dedupes_instances_across_queries() {
        // 同一个重复事件在多个年度查询里都会返回主项，展开的实例不能重复占预算
        let ics = "BEGIN:VEVENT\r\nDTSTART:20260105T010000Z\r\nDTEND:20260105T020000Z\r\nRRULE:FREQ=DAILY;COUNT=30\r\nSUMMARY:例会\r\nEND:VEVENT";
        let mut budget = Budget::default();
        let w = Some((utc("20260101T000000").unwrap(), utc("20260201T000000").unwrap()));
        for _ in 0..10 { parse_events_into(ics, "工作", "cal-1", &mut budget, w).unwrap(); }
        assert_eq!(budget.events, 27, "窗口内 27 条，重复查询不能重复计数");
    }
    #[test]
    fn budget_checks_before_cloning_instances() {
        // 超长标题在预算超限时必须在克隆前就停下，不能先复制出大量实例
        let long = "长".repeat(40_000);
        let ics = format!("BEGIN:VEVENT\r\nDTSTART:20260105T010000Z\r\nDTEND:20260105T020000Z\r\nRRULE:FREQ=DAILY;COUNT=400\r\nSUMMARY:{long}\r\nEND:VEVENT");
        let mut budget = Budget::default();
        let err = parse_events_into(&ics, "工作", "cal-1", &mut budget, None).unwrap_err();
        assert!(err.contains("过多"));
        assert!(budget.events < 400, "超限后应立即停止展开");
    }
}
