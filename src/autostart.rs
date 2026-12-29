//! 登录时自动启动。用「登录时触发」的计划任务：注册表 Run 里的程序要等 Explorer 空闲，
//! 再一个接一个启动，前面的软件一慢就跟着等，实测能拖到半分钟以上。
//! 任务只对当前用户、普通权限，创建时不需要管理员；公司策略等原因创建不了时退回 Run。
use crate::config::log;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows::core::{w, BSTR, PCWSTR};
use windows::Win32::System::Com::*;
use windows::Win32::System::Registry::*;
use windows::Win32::System::TaskScheduler::*;
use windows::Win32::System::Variant::VARIANT;

/// 由任务启动时带的参数：这时 Explorer 可能还没准备好，要先等任务栏
pub const ARG: &str = "--logon";
/// 等系统初始化剪贴板历史等登录组件，再接管任务栏。手动启动不等待。
const LOGON_DELAY: &str = "PT3S";
const RUN: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
/// 任务管理器「启动应用」里的开关，首字节是奇数表示被用户禁用
const APPROVED: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run");
const NAME: PCWSTR = w!("DeskGlaze");
const OLD: PCWSTR = w!("PerfreeDock");

/// 设置页每次重画都会问，短时间内用上次的结果
static SEEN: Mutex<Option<(Instant, bool)>> = Mutex::new(None);
/// 迁移在后台线程，别和界面上的开关同时改
static LOCK: Mutex<()> = Mutex::new(());

pub fn on() -> bool {
    let mut s = SEEN.lock().unwrap();
    if let Some((t, v)) = *s { if t.elapsed() < Duration::from_secs(3) { return v; } }
    let v = run_on(NAME) || task_on();
    *s = Some((Instant::now(), v));
    v
}

pub fn set(on: bool) {
    let _l = LOCK.lock().unwrap();
    if on {
        let Ok(e) = std::env::current_exe() else { return };
        enable(&e.to_string_lossy());
    } else {
        run_del(NAME);
        if let Err(e) = task_del() { log(&format!("删除自启动任务失败: {e}")); }
    }
    *SEEN.lock().unwrap() = None;
}

/// 卸载 own 时清掉它的自启动（计划任务 + 注册表 Run，含旧名）。指向另一份程序（比如便携版）的留着。返回有没有清理干净
pub fn clear(own: &str) -> bool {
    let _l = LOCK.lock().unwrap();
    let ours = |e: Option<&str>| ours(e, own, |e| std::path::Path::new(e).exists());
    for n in [NAME, OLD] { if run_get(n).is_none_or(|v| ours(exe_of(&v))) { run_del(n); } }
    let r = if task_info().is_some_and(|(_, xml)| !ours(command_from_xml(&xml).as_deref())) { Ok(()) } else { task_del() };
    if let Err(e) = &r { log(&format!("删除自启动任务失败: {e}")); }
    *SEEN.lock().unwrap() = None;
    r.is_ok()
}
/// 这一项是 own 的，或者指向的程序已经不在了
fn ours(e: Option<&str>, own: &str, exists: impl Fn(&str) -> bool) -> bool { e.is_none_or(|e| crate::install::same_path(e, own) || !exists(e)) }

/// 把旧版本写在 Run 里的自启动换成计划任务；安装版启动时顺便把仍指向便携版的自启动切过来。
/// 被用户在任务管理器或计划任务里禁用的不动
pub fn migrate() {
    let _ = std::thread::Builder::new().stack_size(256 * 1024).spawn(|| {
        unsafe { let _ = CoInitializeEx(None, COINIT_MULTITHREADED); }
        {
            let _l = LOCK.lock().unwrap();
            let cur = std::env::current_exe().ok();
            let installed = cur.as_deref().is_some_and(crate::install::is_installed_exe);
            let cur_s = cur.as_deref().map(|p| p.to_string_lossy().into_owned());
            // 旧名的程序换成当前程序
            if run_on(OLD) {
                if let Some(e) = &cur_s { if enable(e) { run_del(OLD); } }
            } else if run_on(NAME) {
                let old = run_get(NAME).as_deref().and_then(exe_of).map(String::from);
                // 安装版切到当前安装路径；便携版或开发版沿用原登记路径
                let target = if installed {
                    cur_s.clone()
                } else {
                    old.clone().filter(|e| std::path::Path::new(e).exists())
                };
                if let Some(target) = target {
                    match task_add(&target) {
                        Ok(()) => { run_del(NAME); log("自启动已改用计划任务"); }
                        Err(e) => {
                            if installed && !old.as_deref().is_some_and(|o| crate::install::same_path(o, &target)) {
                                if run_set(NAME, &format!("\"{target}\"")) {
                                    log("自启动已切换到当前安装路径");
                                }
                            } else {
                                log(&format!("自启动无法改用计划任务，继续用注册表: {e}"));
                            }
                        }
                    }
                }
            } else if let (Some(cur), Some((true, xml))) = (&cur_s, task_info()) {
                if let Some(updated) = update_task_xml(&xml, cur, installed) {
                    match sid().and_then(|sid| register(&sid, &updated, TASK_UPDATE)) {
                        Ok(()) => log("已更新登录自启动任务"),
                        Err(e) => log(&format!("更新自启动任务失败: {e}")),
                    }
                }
            }
            *SEEN.lock().unwrap() = None;
        }
        unsafe { CoUninitialize(); }
    });
}

/// 等 Explorer 的任务栏出来并能回应，否则藏不住它、托盘也接管不了
pub fn wait_shell() {
    let t = Instant::now();
    // 别的软件也可能藏着任务栏，过了 5 秒就不再要求它看得见
    while !crate::taskbar::ready(t.elapsed() < Duration::from_secs(5)) {
        if t.elapsed() > Duration::from_secs(60) { return log("等不到系统任务栏，直接启动"); }
        std::thread::sleep(Duration::from_millis(100));
    }
    // 刚显示出来时 Explorer 还在排自己的图标
    std::thread::sleep(Duration::from_millis(500));
    log(&format!("登录启动，等任务栏用了 {} ms", t.elapsed().as_millis()));
}

fn enable(exe: &str) -> bool {
    match task_add(exe) {
        Ok(()) => { run_del(NAME); true }
        Err(e) => {
            log(&format!("创建自启动任务失败，改用注册表: {e}"));
            run_set(NAME, &format!("\"{exe}\""))
        }
    }
}

// ---------- 注册表 ----------

fn run_get(name: PCWSTR) -> Option<String> {
    let mut b = [0u16; 1024];
    let mut n = size_of_val(&b) as u32;
    unsafe { RegGetValueW(HKEY_CURRENT_USER, RUN, name, RRF_RT_REG_SZ, None, Some(b.as_mut_ptr() as _), Some(&mut n)) }.is_ok()
        .then(|| String::from_utf16_lossy(&b[..n as usize / 2]).trim_end_matches('\0').to_string())
}
/// 登记了，并且没有被任务管理器禁用
fn run_on(name: PCWSTR) -> bool {
    if run_get(name).is_none() { return false; }
    let mut b = [0u8; 64];
    let mut n = b.len() as u32;
    let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, APPROVED, name, RRF_RT_REG_BINARY, None, Some(b.as_mut_ptr() as _), Some(&mut n)) };
    r.is_err() || n == 0 || b[0] & 1 == 0
}
fn run_set(name: PCWSTR, v: &str) -> bool {
    let s: Vec<u16> = v.encode_utf16().chain([0]).collect();
    unsafe {
        let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, APPROVED, name);
        RegSetKeyValueW(HKEY_CURRENT_USER, RUN, name, REG_SZ.0, Some(s.as_ptr() as _), (s.len() * 2) as u32).is_ok()
    }
}
fn run_del(name: PCWSTR) {
    unsafe {
        let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, name);
        let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, APPROVED, name);
    }
}
/// 命令行里的程序路径
fn exe_of(s: &str) -> Option<&str> {
    let s = s.trim();
    let e = match s.strip_prefix('"') { Some(r) => r.split('"').next()?, None => s };
    (!e.is_empty()).then_some(e)
}

// ---------- 计划任务 ----------

/// 每个用户一个任务
fn task_name(sid: &str) -> BSTR { BSTR::from(format!("DeskGlaze Autostart {sid}")) }
fn folder() -> windows::core::Result<ITaskFolder> {
    unsafe {
        let s: ITaskService = CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER)?;
        let no = VARIANT::default();
        s.Connect(&no, &no, &no, &no)?;
        s.GetFolder(&BSTR::from("\\"))
    }
}
fn sid() -> windows::core::Result<String> { crate::admin::user_sid().ok_or_else(windows::core::Error::from_thread) }

fn task_on() -> bool {
    let f = || unsafe { folder()?.GetTask(&task_name(&sid()?))?.Enabled() };
    f().is_ok_and(|v: windows::Win32::Foundation::VARIANT_BOOL| v.as_bool())
}
/// 自启动任务是否启用，以及完整定义。迁移时保留用户调整过的设置。
fn task_info() -> Option<(bool, String)> {
    unsafe {
        let task = folder().ok()?.GetTask(&task_name(&sid().ok()?)).ok()?;
        let xml = task.Xml().ok()?.to_string();
        Some((task.Enabled().ok()?.as_bool(), xml))
    }
}
/// 计划任务里存在且未禁用的登录触发器（XML 默认缺省 Enabled 为 true）
fn enabled_logon(xml: &str) -> Option<&str> {
    for tail in xml.split("<LogonTrigger").skip(1) {
        let (body, _) = tail.split_once("</LogonTrigger>")?;
        let disabled = body.split_once("<Enabled>")
            .and_then(|(_, t)| t.split_once("</Enabled>"))
            .is_some_and(|(v, _)| v.trim().eq_ignore_ascii_case("false"));
        if !disabled { return Some(body); }
    }
    None
}
/// 只迁移本程序的登录任务。无延迟的旧任务补 3 秒，已有非零延迟的原样保留。
fn update_task_xml(xml: &str, cur: &str, installed: bool) -> Option<String> {
    let old = command_from_xml(xml)?;
    let moved = !crate::install::same_path(&old, cur);
    if moved && !installed { return None; }
    let trigger = enabled_logon(xml)?;
    let mut out = xml.to_owned();
    let delay = format!("<Delay>{LOGON_DELAY}</Delay>");
    if !trigger.contains("<Delay>") {
        out = out.replacen(&format!("<LogonTrigger{trigger}"), &format!("<LogonTrigger{trigger}{delay}"), 1);
    } else if trigger.contains("<Delay>PT0S</Delay>") {
        out = out.replacen(trigger, &trigger.replace("<Delay>PT0S</Delay>", &delay), 1);
    }
    if moved {
        let start = out.find("<Command>")? + "<Command>".len();
        let end = start + out[start..].find("</Command>")?;
        out.replace_range(start..end, &quoted_command(cur));
    }
    (out != xml).then_some(out)
}
fn xml_unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i + 1..];
        if let Some(r) = rest.strip_prefix("amp;") { out.push('&'); rest = r; }
        else if let Some(r) = rest.strip_prefix("lt;") { out.push('<'); rest = r; }
        else if let Some(r) = rest.strip_prefix("gt;") { out.push('>'); rest = r; }
        else if let Some(r) = rest.strip_prefix("quot;") { out.push('"'); rest = r; }
        else if let Some(r) = rest.strip_prefix("apos;") { out.push('\''); rest = r; }
        else { out.push('&'); }
    }
    out.push_str(rest);
    out
}
/// 从计划任务 XML 里取出 <Command> 指向的程序路径
fn command_from_xml(xml: &str) -> Option<String> {
    let (_, tail) = xml.split_once("<Command>")?;
    let (inner, _) = tail.split_once("</Command>")?;
    let decoded = xml_unescape(inner);
    exe_of(&decoded).map(String::from)
}
fn task_add(exe: &str) -> windows::core::Result<()> {
    let sid = sid()?;
    register(&sid, &task_xml(&sid, exe), TASK_CREATE_OR_UPDATE)
}
fn register(sid: &str, xml: &str, flags: TASK_CREATION) -> windows::core::Result<()> {
    let no = VARIANT::default();
    unsafe { folder()?.RegisterTask(&task_name(sid), &BSTR::from(xml), flags.0, &no, &no, TASK_LOGON_INTERACTIVE_TOKEN, &no)?; }
    Ok(())
}
/// 本来就没有也算成功
fn task_del() -> windows::core::Result<()> {
    let (f, n) = (folder()?, task_name(&sid()?));
    unsafe { f.DeleteTask(&n, 0) }.or_else(|e| if e.code() == windows::Win32::Foundation::ERROR_FILE_NOT_FOUND.to_hresult() { Ok(()) } else { Err(e) })
}

fn quoted_command(exe: &str) -> String {
    let exe = exe.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    format!("\"{exe}\"")
}
fn task_xml(sid: &str, exe: &str) -> String {
    let command = quoted_command(exe);
    // 优先级默认是 7（低于正常），从 Dock 打开的程序也会继承，所以要改成正常；
    // 默认还会在用电池时不启动、三天后强制结束
    format!(r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Description>DeskGlaze: start when I sign in</Description></RegistrationInfo>
  <Triggers><LogonTrigger><Enabled>true</Enabled><UserId>{sid}</UserId><Delay>{LOGON_DELAY}</Delay></LogonTrigger></Triggers>
  <Principals><Principal id="Author"><UserId>{sid}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>LeastPrivilege</RunLevel></Principal></Principals>
  <Settings>
    <MultipleInstancesPolicy>Parallel</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>4</Priority>
  </Settings>
  <Actions Context="Author"><Exec><Command>{command}</Command><Arguments>{ARG}</Arguments><WorkingDirectory>%USERPROFILE%</WorkingDirectory></Exec></Actions>
</Task>
"#)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exe_from_command() {
        assert_eq!(exe_of(r#""D:\a b\x.exe""#), Some(r"D:\a b\x.exe"));
        assert_eq!(exe_of(r#""D:\a b\x.exe" --y"#), Some(r"D:\a b\x.exe"));
        assert_eq!(exe_of(r"D:\a b\x.exe"), Some(r"D:\a b\x.exe"));
        assert_eq!(exe_of("\"\""), None);
        assert_eq!(exe_of(" "), None);
    }
    #[test]
    fn clears_only_its_own() {
        let own = r"C:\Users\a\AppData\Local\Programs\DeskGlaze\deskglaze.exe";
        assert!(ours(Some(&own.to_uppercase()), own, |_| true));
        assert!(!ours(Some(r"D:\soft\DeskGlaze\deskglaze.exe"), own, |_| true));
        assert!(ours(Some(r"D:\gone\deskglaze.exe"), own, |_| false));
        assert!(ours(None, own, |_| true));
    }
    #[test]
    fn command_from_task_xml() {
        let x = task_xml("S-1-5-21-1", r"C:\A & B\DeskGlaze\deskglaze.exe");
        assert_eq!(command_from_xml(&x).as_deref(), Some(r"C:\A & B\DeskGlaze\deskglaze.exe"));
        assert_eq!(
            command_from_xml(r"<Exec><Command>&quot;D:\a &amp; b\x.exe&quot;</Command></Exec>").as_deref(),
            Some(r"D:\a & b\x.exe")
        );
        assert_eq!(
            command_from_xml(r"<Exec><Command>D:\a&amp;quot;b\x.exe</Command></Exec>").as_deref(),
            Some(r"D:\a&quot;b\x.exe")
        );
        assert_eq!(command_from_xml("<Exec><Command>  </Command></Exec>"), None);
        assert_eq!(command_from_xml("<Exec></Exec>"), None);
        assert!(enabled_logon(&x).is_some());
        assert!(enabled_logon("<Triggers><LogonTrigger><UserId>S-1</UserId></LogonTrigger></Triggers>").is_some());
        assert!(enabled_logon("<Triggers><LogonTrigger><Enabled>false</Enabled></LogonTrigger></Triggers>").is_none());
        assert!(enabled_logon("<Triggers><BootTrigger><Enabled>true</Enabled></BootTrigger></Triggers>").is_none());
    }
    #[test]
    fn logon_delay_migrates_once_and_respects_custom_tasks() {
        let exe = r"C:\A & B\deskglaze.exe";
        let fresh = task_xml("S-1-5-21-1", exe);
        let old = fresh.replace("<Delay>PT3S</Delay>", "");
        assert_ne!(old, fresh);
        assert_eq!(update_task_xml(&old, exe, false).as_ref(), Some(&fresh));
        assert_eq!(update_task_xml(&fresh.replace("PT3S", "PT0S"), exe, true).as_ref(), Some(&fresh));
        assert!(update_task_xml(&fresh, exe, true).is_none());
        assert!(update_task_xml(&old.replace("<Enabled>true", "<Enabled>false"), exe, true).is_none());
        let other = r"D:\Other & Co\deskglaze.exe";
        assert!(update_task_xml(&old, other, false).is_none());
        let custom = fresh.replace("PT3S", "PT15S");
        assert!(update_task_xml(&custom, exe, true).is_none());
        let moved = update_task_xml(&custom, other, true).unwrap();
        assert!(moved.contains("<Delay>PT15S</Delay>"));
        assert_eq!(command_from_xml(&moved).as_deref(), Some(other));
    }
    /// 真的登记再删掉，不碰注册表。会动到真实的自启动任务，已经有了就不测
    #[test]
    #[ignore]
    fn live() {
        unsafe { let _ = CoInitializeEx(None, COINIT_MULTITHREADED); }
        assert!(!task_on(), "已有自启动任务");
        task_add(&std::env::current_exe().unwrap().to_string_lossy()).unwrap();
        let on = task_on();
        task_del().unwrap();
        assert!(on && !task_on());
        task_del().unwrap();
        assert!(crate::taskbar::ready(false));
    }
    /// 只让系统校验格式，不真的登记
    #[test]
    fn xml_is_valid() {
        let sid = sid().unwrap();
        let x = task_xml(&sid, r"C:\A & B\x.exe");
        assert!(x.contains(r#"<Command>"C:\A &amp; B\x.exe"</Command><Arguments>--logon</Arguments>"#));
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let no = VARIANT::default();
            folder().unwrap().RegisterTask(&task_name("test"), &BSTR::from(x), TASK_VALIDATE_ONLY.0, &no, &no, TASK_LOGON_INTERACTIVE_TOKEN, &no).map(|_| ()).or_else(|e| if e.code().is_ok() { Ok(()) } else { Err(e) }).unwrap();
        }
    }
}
