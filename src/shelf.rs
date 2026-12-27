//! 桌面分组卡片：贴在桌面层（所有窗口/游戏下面、桌面图标上面）的原生毛玻璃文件夹卡片。
//! 直接复用 DeskGlaze 的 DirectComposition/Direct2D Surface 与 g.plate 材质，支持：
//! - 独立透明度实时调节（标题栏 − / % / + 按钮、标题栏滚轮、右键预设、设置滑块）
//! - 图标大小实时调节（Ctrl+滚轮、右键预设、设置滑块）
//! - 拖动标题栏跨屏自由摆放并记忆位置（shelf.state）
//! - 拖拽卡片内图标在同组排序或跨组移动（带跨屏半透明浮影、目标高亮边框、插入指示线、边缘自动滚动）
//! - 折叠/展开分组、图标悬停高亮、单击直达启动、悬停 × 一键移除
//! - 拖拽文件/快捷方式到卡片内直接加入分组
//! - 右键图标（打开 / 移到其他分组 / 固定到 Dock / 打开位置 / 移除）与右键卡片空白处菜单
use crate::app::*;
use crate::gfx::*;
use crate::popup::*;
use crate::{config, tasks, SURF_CLASS};
use std::collections::HashMap;
use std::path::PathBuf;
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, ReleaseCapture, SetCapture, VK_CONTROL};
use windows::Win32::UI::Shell::DragAcceptFiles;
use windows::Win32::UI::WindowsAndMessaging::{ChangeWindowMessageFilterEx, GetCursorPos, MSGFLT_ALLOW, WM_DROPFILES};

const COLS: usize = 4;
const PAD: f32 = 12.0;
const HEAD_H: f32 = 34.0;
const RAD: f32 = 18.0;
const DEFAULT_X: f32 = 28.0;
const DEFAULT_Y: f32 = 28.0;
const STACK_GAP: f32 = 14.0;

pub const ICON_PREFIX: &str = "shelfitem:";

#[derive(Clone, Copy)]
struct Metrics {
    icon: f32,
    cell_w: f32,
    cell_h: f32,
    card_w: f32,
    font_sz: f32,
    label_chars: usize,
    max_body_h: f32,
}

fn metrics(icon_sz: f32) -> Metrics {
    let icon = icon_sz.clamp(24.0, 72.0);
    let cell_w = (icon * 1.65 + 16.0).max(66.0).round();
    let cell_h = (icon + 34.0).max(62.0).round();
    let card_w = PAD * 2.0 + COLS as f32 * cell_w;
    let font_sz = (10.5 + (icon - 38.0) * 0.06).clamp(10.0, 13.0);
    let label_chars = ((cell_w - 6.0) / (font_sz * 0.95)).floor().clamp(5.0, 11.0) as usize;
    let max_body_h = (cell_h * 5.0 + 16.0).clamp(340.0, 560.0);
    Metrics { icon, cell_w, cell_h, card_w, font_sz, label_chars, max_body_h }
}

/// 将相对主屏左上角 (origin.left, origin.top) 的逻辑矩形 (x, y, w, h) 限制在全部显示器的联合范围内。
/// 横向允许跨屏无缝拖动；纵向取与窗口横向重叠的显示器并集，避免滑出较矮屏幕底部。
pub(crate) fn clamp_to_displays(origin: RECT, scale: f32, x: f32, y: f32, w: f32, h: f32) -> (f32, f32) {
    let mons: Vec<(f32, f32, f32, f32)> = {
        let ds = crate::view::displays();
        let src: Vec<RECT> = if ds.is_empty() { vec![origin] } else { ds.into_iter().map(|i| i.rect).collect() };
        src.into_iter()
            .map(|r| (
                (r.left - origin.left) as f32 / scale,
                (r.top - origin.top) as f32 / scale,
                (r.right - origin.left) as f32 / scale,
                (r.bottom - origin.top) as f32 / scale,
            ))
            .collect()
    };
    let vl = mons.iter().map(|m| m.0).fold(f32::INFINITY, f32::min);
    let vr = mons.iter().map(|m| m.2).fold(f32::NEG_INFINITY, f32::max);
    let nx = x.clamp(vl, (vr - w).max(vl));
    let cx = nx + w * 0.5;
    let overlap: Vec<(f32, f32, f32, f32)> = mons.iter().copied().filter(|m| m.2 > nx && m.0 < nx + w).collect();
    let (dt, db) = if !overlap.is_empty() {
        (
            overlap.iter().map(|m| m.1).fold(f32::INFINITY, f32::min),
            overlap.iter().map(|m| m.3).fold(f32::NEG_INFINITY, f32::max),
        )
    } else {
        let best = mons
            .iter()
            .copied()
            .min_by(|a, b| (((a.0 + a.2) * 0.5 - cx).abs()).total_cmp(&((b.0 + b.2) * 0.5 - cx).abs()))
            .unwrap_or((0.0, 0.0, w, h));
        (best.1, best.3)
    };
    let ny = y.clamp(dt, (db - h).max(dt));
    (nx, ny)
}

#[derive(Clone, Debug)]
enum HitKind {
    MinusAlpha,
    PlusAlpha,
    ToggleFold,
    Item(String),
    DeleteItem(String),
    Header,
}

pub struct ShelfDrag {
    pub from_card: usize,
    pub from_group: String,
    pub path: String,
    pub label: String,
    pub start: (f32, f32),
    pub cur: (f32, f32),
    pub active: bool,
    pub over_card: Option<usize>,
    pub insert_idx: Option<usize>,
    pub ghost: Option<Surface>,
    pub ghost_sz: (f32, f32),
}

pub struct ShelfCard {
    pub name: String,
    pub surf: Surface,
    pub at: (f32, f32),
    pub size: (f32, f32),
    pub scroll: f32,
    pub max_scroll: f32,
    pub mouse: (f32, f32),
    pub dirty: bool,
    pub down: bool,
    pub moved: bool,
    pub selected: bool,
    grab: (f32, f32),
    hits: Vec<(R, HitKind)>,
}

impl ShelfCard {
    fn new(g: &Gfx, name: String, at: (f32, f32), scale: f32, card_w: f32) -> windows::core::Result<ShelfCard> {
        let surf = Surface::new(g, SURF_CLASS, false, scale)?;
        surf.sink();
        unsafe {
            DragAcceptFiles(surf.hwnd, true);
            for m in [WM_DROPFILES, 0x49] {
                let _ = ChangeWindowMessageFilterEx(surf.hwnd, m, MSGFLT_ALLOW, None);
            }
        }
        Ok(ShelfCard {
            name,
            surf,
            at,
            size: (card_w, HEAD_H),
            scroll: 0.0,
            max_scroll: 0.0,
            mouse: (-1.0, -1.0),
            dirty: true,
            down: false,
            moved: false,
            selected: false,
            grab: (0.0, 0.0),
            hits: vec![],
        })
    }

    fn hit_at(&self, x: f32, y: f32) -> Option<&HitKind> {
        self.hits.iter().rev().find(|(r, _)| r.has(x, y)).map(|(_, k)| k)
    }
}

fn state_file() -> PathBuf {
    config::dir().join("shelf.state")
}

fn load_positions() -> HashMap<String, (f32, f32)> {
    let mut map = HashMap::new();
    let Ok(text) = std::fs::read_to_string(state_file()) else { return map };
    for line in text.lines() {
        let mut parts = line.rsplitn(3, '|');
        let (Some(y_s), Some(x_s), Some(name)) = (parts.next(), parts.next(), parts.next()) else { continue };
        if let (Ok(x), Ok(y)) = (x_s.trim().parse::<f32>(), y_s.trim().parse::<f32>()) {
            if x.is_finite() && y.is_finite() && !name.is_empty() {
                map.insert(name.to_string(), (x, y));
            }
        }
    }
    map
}

fn save_positions(cards: &[ShelfCard]) {
    let mut map = load_positions();
    for c in cards {
        map.insert(c.name.clone(), c.at);
    }
    let mut out = String::new();
    for (name, (x, y)) in map {
        let clean = name.replace(['|', '\n', '\r'], " ");
        out += &format!("{clean}|{x:.1}|{y:.1}\n");
    }
    let _ = std::fs::write(state_file(), out);
}

fn display_name(path: &str) -> String {
    if path.starts_with(crate::launcher::PREFIX) {
        thread_local! {
            static NAMES: std::cell::RefCell<HashMap<String, String>> = Default::default();
        }
        return NAMES.with(|cache| {
            let mut m = cache.borrow_mut();
            if let Some(cached) = m.get(path) {
                return cached.clone();
            }
            let resolved = APPS
                .lock()
                .unwrap()
                .iter()
                .find(|a| a.target.eq_ignore_ascii_case(path))
                .map(|a| a.name.clone())
                .or_else(|| tasks::display_name(path))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| {
                    let s = path.strip_prefix(crate::launcher::PREFIX).unwrap_or(path);
                    let s = s.split('!').next().unwrap_or(s);
                    let s = s.rsplit(['\\', '/']).next().unwrap_or(s);
                    s.split('_').next().unwrap_or(s).to_string()
                });
            m.insert(path.to_string(), resolved.clone());
            resolved
        });
    }
    let base = path.rsplit(['\\', '/']).next().unwrap_or(path);
    let lower = base.to_ascii_lowercase();
    for ext in [".lnk", ".url", ".bat", ".cmd", ".exe"] {
        if lower.ends_with(ext) && base.len() > ext.len() {
            return base[..base.len() - ext.len()].to_string();
        }
    }
    base.to_string()
}

fn card_height(count: usize, fold: bool, m: Metrics) -> (f32, f32) {
    if fold {
        return (HEAD_H, 0.0);
    }
    let rows = count.max(1).div_ceil(COLS);
    let raw_body = rows as f32 * m.cell_h + 10.0;
    let body = raw_body.min(m.max_body_h);
    let max_scroll = (raw_body - body).max(0.0);
    (HEAD_H + body, max_scroll)
}

const CATEGORY_ORDER: [&str; 8] = [
    "常用办公",
    "AI 工具",
    "设计创作",
    "开发工具",
    "游戏娱乐",
    "网盘与工具",
    "文件夹与文档",
    "其他应用",
];

fn known_folder(id: &windows::core::GUID) -> Option<std::path::PathBuf> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{SHGetKnownFolderPath, KF_FLAG_DEFAULT};
    unsafe {
        let pw = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let s = pw.to_string().ok();
        CoTaskMemFree(Some(pw.0 as _));
        s.filter(|p| !p.is_empty()).map(std::path::PathBuf::from)
    }
}

fn scan_desktop_items() -> Vec<String> {
    use std::collections::HashSet;
    use std::os::windows::fs::MetadataExt;
    use windows::Win32::UI::Shell::{FOLDERID_Desktop, FOLDERID_PublicDesktop};
    let mut dirs: Vec<std::path::PathBuf> = Vec::new();
    let mut push_dir = |p: std::path::PathBuf| {
        if p.is_dir() && !dirs.iter().any(|d| d.to_string_lossy().eq_ignore_ascii_case(&p.to_string_lossy())) {
            dirs.push(p);
        }
    };
    if let Some(d) = known_folder(&FOLDERID_Desktop) { push_dir(d); }
    if let Some(d) = known_folder(&FOLDERID_PublicDesktop) { push_dir(d); }
    if let Some(u) = std::env::var_os("USERPROFILE") {
        push_dir(std::path::PathBuf::from(u).join("Desktop"));
    }
    if let Some(od) = std::env::var_os("OneDrive").or_else(|| std::env::var_os("OneDriveConsumer")) {
        let base = std::path::PathBuf::from(od);
        push_dir(base.join("Desktop"));
        push_dir(base.join("桌面"));
    }
    if let Some(pubd) = std::env::var_os("PUBLIC") {
        push_dir(std::path::PathBuf::from(pubd).join("Desktop"));
    }
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for dir in dirs {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for entry in rd.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().map(|s| s.to_string_lossy().into_owned()) else { continue };
            let low = name.to_lowercase();
            if low == "desktop.ini" || low == "deskglaze.exe" || low.starts_with('.') || low.ends_with(".tmp") {
                continue;
            }
            if let Ok(meta) = entry.metadata() {
                let attrs = meta.file_attributes();
                // FILE_ATTRIBUTE_HIDDEN (0x2) | FILE_ATTRIBUTE_SYSTEM (0x4)
                if (attrs & (0x2 | 0x4)) != 0 { continue; }
            }
            if seen.insert(low) {
                out.push(path.to_string_lossy().into_owned());
            }
        }
    }
    out.sort_by(|a, b| display_name(a).to_lowercase().cmp(&display_name(b).to_lowercase()));
    out
}

fn classify_item(path: &str) -> &'static str {
    let p = std::path::Path::new(path);
    let name = display_name(path).to_lowercase();
    let full = path.to_lowercase();
    let has_any = |keys: &[&str]| keys.iter().any(|k| name.contains(k) || full.contains(k));

    if has_any(&[
        "chatgpt", "openai", "codex", "claude", "anthropic", "gemini", "antigravity",
        "grok", "deepseek", "doubao", "豆包", "kimi", "qwen", "通义", "文心", "yuanbao", "元宝",
        "aionui", "lm studio", "ollama", "comfyui", "stable diffusion", "midjourney",
        "flow", "cursor", "windsurf", "copilot", "muse", "dify", "n8n", "cherry", "anythingllm",
        "perplexity", "sora", "kling", "可灵", "即梦", "剪映ai", "notebooklm", "opencode",
    ]) {
        return "AI 工具";
    }
    if has_any(&[
        "photoshop", "illustrator", "premiere", "after effects", "lightroom", "indesign", "adobe",
        "blender", "cinema 4d", "c4d", "maxon", "3ds max", "maya", "zbrush", "houdini",
        "coreldraw", "figma", "sketch", "canva", "eagle", "obs", "jianying", "剪映", "capcut",
        "davinci", "bambu", "prusa", "cura", "procreate", "krita", "gimp", "aseprite",
        "格式工厂", "pr ", "ae ", "ps ", "ai ", "lrc", "cdr",
    ]) {
        return "设计创作";
    }
    if has_any(&[
        "visual studio", "vscode", "code", "jetbrains", "intellij", "pycharm", "webstorm",
        "clion", "goland", "rider", "datagrip", "android studio", "xcode", "git", "github",
        "docker", "postman", "apifox", "wireshark", "fiddler", "navicat", "dbeaver",
        "vmware", "virtualbox", "wsl", "powershell", "terminal", "终端", "python", "node",
        "sublime", "notepad++", "unity", "unreal", "godot", "miniconda", "anaconda", "cmake",
        "putty", "xshell", "mobaxterm", "termius", "tabby", "workbench", "mysql", "redis",
    ]) {
        return "开发工具";
    }
    if has_any(&[
        "steam", "epic", "wegame", "battlenet", "战网", "ubisoft", "origin", "ea ", "riot",
        "valorant", "league", "英雄联盟", "原神", "genshin", "星穹铁道", "star rail", "鸣潮",
        "黑神话", "minecraft", "roblox", "xbox", "gog", "itch", "emu", "emulator", "雷电",
        "mumu", "bluestacks", "uu加速器", "雷神", "biubiu", "饿饭", "加速器", "虎牙", "斗鱼",
        "bilibili", "哔哩哔哩", "netflix", "爱奇艺", "优酷", "芒果", "腾讯视频", "抖音", "tiktok",
        "spotify", "网易云", "qq音乐", "酷狗", "potplayer", "vlc", "mpv",
    ]) {
        return "游戏娱乐";
    }
    if has_any(&[
        "夸克", "quark", "百度网盘", "baidunetdisk", "阿里云盘", "alipan", "115", "pikpak",
        "onedrive", "google drive", "dropbox", "icloud", "迅雷", "thunder", "aria", "qbittorrent",
        "idm", "motrix", "todesk", "向日葵", "sunlogin", "teamviewer", "anydesk", "uu远程",
        "parsec", "clash", "v2ray", "shadowrocket", "flclash", "mihomo", "proxifier",
        "wallpaper", "amd ", "nvidia", "intel", "geforce", "msi afterburner", "hwinfo",
        "cpu-z", "gpu-z", "crystaldisk", "powertoys", "everything", "bandizip", "7-zip", "winrar",
        "geek", "dism++", "ccleaner", "anki", "ok-ma", "1panel", "华为云", "tailscale", "zerotier",
        "syncthing", "bitwarden", "1password", "keepass", "机智启动器", "utools", "listary",
    ]) {
        return "网盘与工具";
    }
    if has_any(&[
        "chrome", "edge", "firefox", "brave", "arc", "vivaldi", "opera", "safari",
        "微信", "wechat", "qq", "tim", "telegram", "discord", "slack", "teams", "zoom",
        "腾讯会议", "钉钉", "dingtalk", "飞书", "feishu", "lark", "企业微信",
        "word", "excel", "powerpoint", "outlook", "onenote", "wps", "office", "libreoffice",
        "notion", "obsidian", "typora", "logseq", "语雀", "印象笔记", "pdf", "acrobat", "foxit",
        "mail", "thunderbird", "网易邮箱",
    ]) {
        return "常用办公";
    }
    if p.is_dir() || has_any(&[
        ".pdf", ".doc", ".docx", ".xls", ".xlsx", ".ppt", ".pptx", ".txt", ".md", ".csv",
        ".zip", ".rar", ".7z", ".png", ".jpg", ".jpeg", ".gif", ".webp", ".mp4", ".mkv", ".mp3", ".wav",
    ]) {
        return "文件夹与文档";
    }
    "其他应用"
}

fn shorten_label(s: &str, max_chars: usize) -> String {
    if s.chars().count() > max_chars {
        s.chars().take(max_chars.saturating_sub(1)).chain(['…']).collect()
    } else {
        s.to_string()
    }
}

fn point_in_rect(r: RECT, px: i32, py: i32) -> bool {
    px >= r.left && px < r.right && py >= r.top && py < r.bottom
}

impl App {
    /// 判断物理坐标 (px, py) 所在显示器是否处于全屏状态
    pub fn point_screen_full(&self, px: i32, py: i32) -> bool {
        if point_in_rect(self.screen, px, py) {
            return self.full;
        }
        for v in &self.rest {
            if point_in_rect(v.screen, px, py) {
                return v.full;
            }
        }
        self.full
    }

    /// 光标相对当前主屏左上角的逻辑坐标（支持跨屏负坐标或 > 主屏宽度坐标）
    pub fn cursor_logical(&self) -> (f32, f32) {
        let mut pt = POINT::default();
        unsafe { let _ = GetCursorPos(&mut pt); }
        ((pt.x - self.screen.left) as f32 / self.scale, (pt.y - self.screen.top) as f32 / self.scale)
    }

    /// 在光标所在的显示器上打开右键菜单
    pub fn open_menu_at_cursor(&mut self, menu: Vec<Mi>) {
        let mut pt = POINT::default();
        unsafe { let _ = GetCursorPos(&mut pt); }
        let vi = self.mouse_view();
        self.at_view(vi, |a| {
            let mx = (pt.x - a.screen.left) as f32 / a.scale;
            let my = (pt.y - a.screen.top) as f32 / a.scale;
            a.open(Kind::Menu(menu), At::Point(mx, my));
        });
    }

    /// 取消正在进行的桌面卡片图标拖拽
    pub fn shelf_drag_cancel(&mut self) -> bool {
        if self.shelf_drag.take().is_some() {
            unsafe { let _ = ReleaseCapture(); }
            self.shelf_redraw();
            true
        } else {
            false
        }
    }

    /// 同步桌面分组卡片与 cfg.groups；支持跨屏摆放并按各自屏幕全屏状态自动隐藏
    pub fn shelf_sync(&mut self) {
        if self.away() { return; }
        self.shelf_drag = None;
        if !self.cfg.shelf {
            self.shelves.clear();
            return;
        }
        static AUTO_RAN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if self.cfg.groups.is_empty() && !AUTO_RAN.swap(true, std::sync::atomic::Ordering::Relaxed) {
            self.shelf_auto_classify(true);
            return;
        }
        if self.cfg.groups.is_empty() {
            self.shelves.clear();
            return;
        }
        let m = metrics(self.cfg.shelf_icon);
        let saved = load_positions();
        let mut old: HashMap<String, ShelfCard> = self.shelves.drain(..).map(|c| (c.name.clone(), c)).collect();
        let mut next_y = DEFAULT_Y;
        let mut out = Vec::with_capacity(self.cfg.groups.len());
        for g in &self.cfg.groups {
            let (h, max_scroll) = card_height(g.items.len(), g.fold, m);
            let mut card = if let Some(mut c) = old.remove(&g.name) {
                if c.surf.scale != self.scale {
                    let pos = c.at;
                    if let Ok(nc) = ShelfCard::new(&self.g, g.name.clone(), pos, self.scale, m.card_w) {
                        c = nc;
                    }
                }
                c.at = clamp_to_displays(self.screen, self.scale, c.at.0, c.at.1, m.card_w, h);
                c
            } else {
                let pos = saved.get(&g.name).copied().unwrap_or((DEFAULT_X, next_y));
                let clamped = clamp_to_displays(self.screen, self.scale, pos.0, pos.1, m.card_w, h);
                let Ok(c) = ShelfCard::new(&self.g, g.name.clone(), clamped, self.scale, m.card_w) else { continue };
                c
            };
            card.size = (m.card_w, h);
            card.max_scroll = max_scroll;
            card.scroll = card.scroll.clamp(0.0, max_scroll);
            card.dirty = true;
            next_y += h + STACK_GAP;
            out.push(card);
        }
        self.shelves = out;
        self.shelf_draw();
    }

    /// 玻璃材质/缩放改变后重建所有桌面卡片窗口
    pub fn shelf_rebuild(&mut self) {
        if self.away() { return; }
        self.shelf_drag = None;
        let kept: Vec<(String, (f32, f32), f32)> = self.shelves.drain(..).map(|c| (c.name, c.at, c.scroll)).collect();
        if !self.cfg.shelf || self.cfg.groups.is_empty() { return; }
        let m = metrics(self.cfg.shelf_icon);
        let saved = load_positions();
        let mut out = vec![];
        for g in &self.cfg.groups {
            let (at, scroll) = kept
                .iter()
                .find(|(n, _, _)| n == &g.name)
                .map(|(_, at, s)| (*at, *s))
                .unwrap_or_else(|| (saved.get(&g.name).copied().unwrap_or((DEFAULT_X, DEFAULT_Y)), 0.0));
            let (h, max_scroll) = card_height(g.items.len(), g.fold, m);
            let clamped = clamp_to_displays(self.screen, self.scale, at.0, at.1, m.card_w, h);
            let Ok(mut c) = ShelfCard::new(&self.g, g.name.clone(), clamped, self.scale, m.card_w) else { continue };
            c.size = (m.card_w, h);
            c.max_scroll = max_scroll;
            c.scroll = scroll.clamp(0.0, max_scroll);
            c.dirty = true;
            out.push(c);
        }
        self.shelves = out;
        self.shelf_draw();
    }

    /// 同列展开/折叠时，统一避让下方的分组卡片、文件夹传送框与未置顶便利贴，防止重叠
    pub(crate) fn desktop_reflow_column(
        &mut self,
        ax: f32,
        ay: f32,
        aw: f32,
        old_h: f32,
        new_h: f32,
        skip_shelf: Option<usize>,
        skip_folder: Option<usize>,
    ) {
        let delta = new_h - old_h;
        if delta.abs() <= 1.0 { return; }
        let m = metrics(self.cfg.shelf_icon);

        enum ReflowKind { Shelf(usize), Folder(usize), Note(usize) }
        // (kind, left, top, width, height)
        let mut below: Vec<(ReflowKind, f32, f32, f32, f32)> = Vec::new();
        let overlaps_x = |x: f32, w: f32| x < ax + aw - 12.0 && x + w > ax + 12.0;

        for (i, c) in self.shelves.iter().enumerate() {
            if skip_shelf == Some(i) { continue; }
            let ch = self.cfg.groups.iter().find(|gg| gg.name == c.name)
                .map(|gg| card_height(gg.items.len(), gg.fold, m).0)
                .unwrap_or(HEAD_H);
            if overlaps_x(c.at.0, m.card_w) && c.at.1 > ay + 4.0 {
                below.push((ReflowKind::Shelf(i), c.at.0, c.at.1, m.card_w, ch));
            }
        }
        for (i, f) in self.folders.iter().enumerate() {
            if skip_folder == Some(i) { continue; }
            let (fw, fh) = f.size;
            if overlaps_x(f.at.0, fw) && f.at.1 > ay + 4.0 {
                below.push((ReflowKind::Folder(i), f.at.0, f.at.1, fw, fh));
            }
        }
        for (i, n) in self.notes.iter().enumerate() {
            if n.data.top { continue; }
            let (cw, ch) = (n.base_size.0 * n.data.scale, n.base_size.1 * n.data.scale);
            let nx = n.data.at.0 - cw * 0.5;
            let ny = n.data.at.1 - ch * 0.5;
            if overlaps_x(nx, cw) && ny > ay + 4.0 {
                below.push((ReflowKind::Note(i), nx, ny, cw, ch));
            }
        }

        if below.is_empty() { return; }
        below.sort_by(|a, b| a.2.total_cmp(&b.2));

        let gap = 12.0;
        let (mut moved_shelf, mut moved_folder, mut moved_note) = (false, false, false);
        if delta > 0.0 {
            let mut cursor = ay + new_h + gap;
            for (kind, x, cur_y, w, h) in below {
                let ny = cur_y.max(cursor);
                let clamped = clamp_to_displays(self.screen, self.scale, x, ny, w, h);
                cursor = clamped.1 + h + gap;
                if (clamped.1 - cur_y).abs() > 0.1 {
                    match kind {
                        ReflowKind::Shelf(i) => { self.shelves[i].at.1 = clamped.1; moved_shelf = true; }
                        ReflowKind::Folder(i) => { self.folders[i].at.1 = clamped.1; moved_folder = true; }
                        ReflowKind::Note(i) => { self.notes[i].data.at.1 = clamped.1 + h * 0.5; moved_note = true; }
                    }
                }
            }
        } else {
            let mut min_y = ay + new_h + gap;
            for (kind, x, cur_y, w, h) in below {
                let ny = (cur_y + delta).max(min_y);
                let clamped = clamp_to_displays(self.screen, self.scale, x, ny, w, h);
                min_y = clamped.1 + h + gap;
                if (clamped.1 - cur_y).abs() > 0.1 {
                    match kind {
                        ReflowKind::Shelf(i) => { self.shelves[i].at.1 = clamped.1; moved_shelf = true; }
                        ReflowKind::Folder(i) => { self.folders[i].at.1 = clamped.1; moved_folder = true; }
                        ReflowKind::Note(i) => { self.notes[i].data.at.1 = clamped.1 + h * 0.5; moved_note = true; }
                    }
                }
            }
        }

        if moved_shelf {
            save_positions(&self.shelves);
            for c in &mut self.shelves { c.dirty = true; }
            self.shelf_draw();
        }
        if moved_folder {
            self.save_folders_now();
            self.folder_draw_all();
        }
        if moved_note {
            self.save_notes_now();
            self.note_draw_all();
        }
    }

    /// 标记所有卡片需要重绘并立即绘制（透明度、主题、模糊强度变更时调用）
    pub fn shelf_redraw(&mut self) {
        if self.away() { return; }
        for c in &mut self.shelves { c.dirty = true; }
        self.shelf_draw();
    }

    /// 按 Win+D 或全屏切换时按每张卡片所在屏幕同步可见性与桌面层 Z 序
    pub fn shelf_follow(&mut self) {
        if self.away() { return; }
        if !self.cfg.shelf {
            for c in &self.shelves {
                if c.surf.shown.get() { c.surf.show(false); }
            }
            return;
        }
        let (s, q) = (self.scale, self.screen);
        let mut need_draw = false;
        let mut cards = std::mem::take(&mut self.shelves);
        for c in cards.iter_mut() {
            let cx = q.left + ((c.at.0 + c.size.0 * 0.5) * s).round() as i32;
            let cy = q.top + ((c.at.1 + c.size.1 * 0.5) * s).round() as i32;
            if self.point_screen_full(cx, cy) {
                if c.surf.shown.get() { c.surf.show(false); }
            } else if !c.surf.shown.get() {
                c.dirty = true;
                need_draw = true;
            } else {
                c.surf.follow();
            }
        }
        self.shelves = cards;
        if need_draw { self.shelf_draw(); }
    }

    pub fn shelf_draw(&mut self) {
        if self.away() { return; }
        if !self.cfg.shelf {
            for c in &self.shelves {
                if c.surf.shown.get() { c.surf.show(false); }
            }
            return;
        }
        let (s, q) = (self.scale, self.screen);
        let m = metrics(self.cfg.shelf_icon);
        let look = (self.cfg.style, self.cfg.shelf_alpha);
        let blur = self.cfg.blur;
        let pct = format!("{}%", (self.cfg.shelf_alpha * 100.0).round() as u32);
        let drag_info = self
            .shelf_drag
            .as_ref()
            .filter(|d| d.active)
            .map(|d| (d.from_group.clone(), d.path.clone(), d.over_card, d.insert_idx));
        let groups = &self.cfg.groups;
        let mut cards = std::mem::take(&mut self.shelves);
        for (card_idx, card) in cards.iter_mut().enumerate() {
            if !card.dirty { continue; }
            let Some(group) = groups.iter().find(|g| g.name == card.name) else {
                if card.surf.shown.get() { card.surf.show(false); }
                card.dirty = false;
                continue;
            };
            let (h, max_scroll) = card_height(group.items.len(), group.fold, m);
            card.size = (m.card_w, h);
            card.max_scroll = max_scroll;
            card.scroll = card.scroll.clamp(0.0, max_scroll);
            let cx_phys = q.left + ((card.at.0 + m.card_w * 0.5) * s).round() as i32;
            let cy_phys = q.top + ((card.at.1 + h * 0.5) * s).round() as i32;
            if self.point_screen_full(cx_phys, cy_phys) {
                if card.surf.shown.get() { card.surf.show(false); }
                card.dirty = false;
                continue;
            }
            let (pw, ph) = ((m.card_w * s).round() as i32, (h * s).round() as i32);
            let px = q.left + (card.at.0 * s).round() as i32;
            let py = q.top + (card.at.1 * s).round() as i32;
            let sp = (24.0 * s).round() as i32;
            card.surf.place(px - sp, py - sp, pw + sp * 2, ph + sp * 2);
            let plate = R::new(24.0, 24.0, m.card_w, h);
            card.surf.liquid.set(look.0 == config::LIQUID);
            card.surf.glass((look.0 < config::CLEAR).then_some(plate), RAD.min(h / 2.0), blur);
            // 预取图标位图（96px 高清，确保放大到 72px 依然清晰）
            let icons: Vec<_> = if group.fold {
                vec![]
            } else {
                group.items.iter().map(|t| {
                    let key = format!("{ICON_PREFIX}{t}");
                    (t.clone(), self.icons.get(&key, t, 0, 96))
                }).collect()
            };
            let (mx, my) = card.mouse;
            let scroll = card.scroll;
            let is_drop_target = drag_info.as_ref().is_some_and(|(_, _, over, _)| *over == Some(card_idx));
            let is_cross_target = drag_info
                .as_ref()
                .is_some_and(|(fg, _, over, _)| *over == Some(card_idx) && *fg != group.name);
            let dragging_any = drag_info.is_some();
            let desk_ink = self.desktop_ink(self.cfg.shelf_alpha, card.surf.live_lum());
            let mut hits: Vec<(R, HitKind)> = vec![];
            card.surf.draw(&self.g, |g| {
                let rad = RAD.min(h / 2.0);
                g.desktop_ink.set(Some(desk_ink));
                g.plate(plate, rad, look);
                let (fg, fg2) = (g.fg(), g.fg2());

                // 跨卡片拖拽悬停或已多选时显示强调色高亮边框
                if is_cross_target || card.selected {
                    let mut tint = g.accent;
                    tint.a = if is_cross_target { 0.08 } else { 0.05 };
                    g.fill(plate.inset(0.5), (rad - 0.5).max(2.0), tint);
                    let mut edge = g.accent;
                    edge.a = 0.92;
                    g.stroke(plate.inset(1.0), (rad - 1.0).max(2.0), edge, 2.2);
                }

                g.shifted(24.0, 24.0, || {
                // 标题栏热区统一在内容区之后压入，确保永远优先
                let head_r = R::new(0.0, 0.0, m.card_w, HEAD_H);

                // 右侧：透明度 − / 百分比 / + 按钮，以及折叠箭头（先算位置避免小卡片与标题重叠）
                let fold_r = R::new(m.card_w - 28.0, (HEAD_H - 22.0) / 2.0, 22.0, 22.0);
                if fold_r.has(mx, my) { g.fill(fold_r, 6.0, g.hover()); }
                g.glyph(if group.fold { 0xE76C } else { 0xE70D }, fold_r, 10.0, fg2);

                let plus_r = R::new(fold_r.x - 24.0, (HEAD_H - 20.0) / 2.0, 20.0, 20.0);
                if plus_r.has(mx, my) { g.fill(plus_r, 6.0, g.hover()); }
                g.text("+", plus_r, 13.0, false, Al::C, if plus_r.has(mx, my) { fg } else { fg2 });

                let pct_r = R::new(plus_r.x - 34.0, 0.0, 34.0, HEAD_H);
                g.text(&pct, pct_r, 10.5, false, Al::C, fg2);

                let minus_r = R::new(pct_r.x - 20.0, (HEAD_H - 20.0) / 2.0, 20.0, 20.0);
                if minus_r.has(mx, my) { g.fill(minus_r, 6.0, g.hover()); }
                g.text("−", minus_r, 13.0, false, Al::C, if minus_r.has(mx, my) { fg } else { fg2 });

                // 左侧：强调色圆点（已多选时显示勾选徽标）+ 粗体组名 + 数量角标
                if card.selected {
                    let chk = R::new(9.0, (HEAD_H - 14.0) / 2.0, 14.0, 14.0);
                    g.fill(chk, 7.0, g.accent);
                    g.glyph(0xE73E, chk, 8.5, rgba(0xFFFFFF, 1.0));
                } else {
                    g.circle(16.0, HEAD_H / 2.0, 3.5, g.accent);
                }
                let cnt = group.items.len().to_string();
                let cw_badge = (g.width(&cnt, 10.5, false) + 10.0).max(20.0);
                let title_max_w = (minus_r.x - 26.0 - cw_badge - 10.0).max(40.0);
                let title = shorten_label(&group.name, 14);
                g.clip(Some(R::new(26.0, 0.0, title_max_w, HEAD_H)));
                g.text(&title, R::new(26.0, 0.0, title_max_w, HEAD_H), 13.0, true, Al::L, fg);
                g.clip(None);
                let tw = g.width(&title, 13.0, true).min(title_max_w);
                let badge = R::new(26.0 + tw + 6.0, (HEAD_H - 16.0) / 2.0, cw_badge, 16.0);
                g.fill(badge, 8.0, g.track());
                g.text(&cnt, badge, 10.5, false, Al::C, fg2);

                if !group.fold {
                    // 标题栏与内容分隔细线
                    g.fill(R::new(PAD, HEAD_H - 0.8, m.card_w - PAD * 2.0, 0.8), 0.0, g.line());

                    // 内容区裁剪（支持滚动）
                    let body_r = R::new(0.0, HEAD_H, m.card_w, h - HEAD_H);
                    g.clip(Some(body_r));
                    if icons.is_empty() {
                        g.text("拖入桌面快捷方式到此分组", body_r, 12.0, false, Al::C, fg2);
                    } else {
                        for (idx, (path, bmp)) in icons.iter().enumerate() {
                            let col = idx % COLS;
                            let row = idx / COLS;
                            let cx = PAD + col as f32 * m.cell_w;
                            let cy = HEAD_H + 4.0 + row as f32 * m.cell_h - scroll;
                            let r = R::new(cx, cy, m.cell_w, m.cell_h);
                            if cy + m.cell_h < HEAD_H || cy > h { continue; }
                            let is_drag_src_item = drag_info
                                .as_ref()
                                .is_some_and(|(fg, dp, _, _)| *fg == group.name && dp == path);
                            let hovered = !dragging_any && r.has(mx, my) && body_r.has(mx, my);
                            if hovered {
                                g.fill(r.inset(2.0), 10.0, g.hover());
                            }
                            let item_op = if is_drag_src_item { 0.28 } else { 1.0 };
                            let ic_r = R::new(r.x + (m.cell_w - m.icon) / 2.0, r.y + 7.0, m.icon, m.icon);
                            if let Some(b) = bmp {
                                g.image(b, ic_r, item_op);
                            } else {
                                g.fill(ic_r.inset(2.0), 9.0, rgba(0x8E8E93, 0.45 * item_op));
                                let nm = display_name(path);
                                let ch: String = nm.chars().take(1).collect();
                                g.text(&ch, ic_r, (m.icon * 0.42).clamp(12.0, 24.0), true, Al::C, rgba(0xFFFFFF, 0.92 * item_op));
                            }
                            let label = shorten_label(&display_name(path), m.label_chars);
                            let lbl_fg = C { a: fg.a * item_op, ..fg };
                            g.text(&label, R::new(r.x + 2.0, r.y + m.icon + 10.0, m.cell_w - 4.0, 20.0), m.font_sz, false, Al::C, lbl_fg);
                            let hit_top = r.y.max(HEAD_H);
                            let hit_bot = (r.y + r.h).min(h);
                            if hit_bot > hit_top {
                                hits.push((R::new(r.x, hit_top, r.w, hit_bot - hit_top), HitKind::Item(path.clone())));
                            }
                            if hovered {
                                let del_r = R::new(r.x + r.w - 19.0, r.y + 3.0, 16.0, 16.0);
                                if del_r.y >= HEAD_H && del_r.y + del_r.h <= h {
                                    let del_hot = del_r.has(mx, my);
                                    g.fill(del_r, 8.0, if del_hot { rgba(0xFF3B30, 0.96) } else { rgba(0xFF453A, 0.72) });
                                    g.glyph(0xE711, del_r, 7.5, rgba(0xFFFFFF, 1.0));
                                    hits.push((del_r, HitKind::DeleteItem(path.clone())));
                                }
                            }
                        }
                    }

                    // 拖拽排序/跨组投放的竖向插入指示条
                    if is_drop_target {
                        if let Some((ref fg_name, ref drag_path, _, Some(ins))) = drag_info {
                            let peers_len = if fg_name == &group.name {
                                icons.iter().filter(|(p, _)| p != drag_path).count()
                            } else {
                                icons.len()
                            };
                            let slot = ins.min(peers_len);
                            let (bx, by) = if peers_len == 0 {
                                (PAD + 4.0, HEAD_H + 10.0)
                            } else if slot < peers_len {
                                let col = slot % COLS;
                                let row = slot / COLS;
                                (PAD + col as f32 * m.cell_w - 1.5, HEAD_H + 8.0 + row as f32 * m.cell_h - scroll)
                            } else {
                                let last = peers_len - 1;
                                let col = last % COLS;
                                let row = last / COLS;
                                (PAD + (col + 1) as f32 * m.cell_w - 1.5, HEAD_H + 8.0 + row as f32 * m.cell_h - scroll)
                            };
                            g.fill(R::new(bx, by, 3.0, (m.cell_h - 16.0).max(24.0)), 1.5, g.accent);
                        }
                    }

                    g.clip(None);

                    // 细滚动条指示
                    if max_scroll > 0.0 {
                        let vh = h - HEAD_H - 8.0;
                        let thumb_h = (vh * vh / (vh + max_scroll)).max(24.0);
                        let ty = HEAD_H + 4.0 + (vh - thumb_h) * (scroll / max_scroll);
                        g.fill(R::new(m.card_w - 5.0, ty, 3.0, thumb_h), 1.5, g.track());
                    }
                }

                // 标题栏与按钮热区最后压入，确保永远不会被滚上去的图标遮挡
                hits.push((head_r, HitKind::Header));
                hits.push((fold_r, HitKind::ToggleFold));
                hits.push((plus_r, HitKind::PlusAlpha));
                hits.push((minus_r, HitKind::MinusAlpha));
                });
                g.desktop_ink.set(None);
            });
            card.hits = hits;
            card.dirty = false;
        }
        self.shelves = cards;
    }

    /// 智能扫描桌面并自动分类到桌面分组卡片（rebuild=true 全量重建，false 仅补充未归类的新增项）
    pub fn shelf_auto_classify(&mut self, rebuild: bool) {
        if self.away() { return; }
        let items = scan_desktop_items();
        if items.is_empty() && !rebuild { return; }
        let was_empty = self.cfg.groups.is_empty();
        if rebuild {
            self.cfg.groups.clear();
            for cat in CATEGORY_ORDER {
                let list: Vec<String> = items.iter().filter(|p| classify_item(p) == cat).cloned().collect();
                if !list.is_empty() {
                    self.cfg.groups.push(config::Group { name: cat.into(), items: list, fold: false });
                }
            }
        } else {
            let mut seen: std::collections::HashSet<String> = self.cfg.groups.iter()
                .flat_map(|g| g.items.iter())
                .map(|p| p.to_lowercase())
                .collect();
            let mut added = false;
            for p in items {
                let key = p.to_lowercase();
                if seen.contains(&key) { continue; }
                seen.insert(key);
                let cat = classify_item(&p);
                if let Some(g) = self.cfg.groups.iter_mut().find(|g| g.name == cat) {
                    g.items.push(p);
                } else {
                    self.cfg.groups.push(config::Group { name: cat.into(), items: vec![p], fold: false });
                }
                added = true;
            }
            if !added { return; }
        }
        self.cfg.save();
        self.shelf_sync();
        if rebuild || was_empty {
            self.shelf_align(0, "");
        }
    }

    /// 桌面分组卡片多选与对齐：
    /// 0=全部靠右分列排齐，1=全部靠左分列排齐，2=当前列排齐；
    /// 3=已选左对齐，4=已选右对齐，5=已选顶对齐，6=已选底对齐，7=已选纵向等距排齐，8=已选横向等距排齐；
    /// 10=切换选中，11=全选，12=取消全选
    pub fn shelf_align(&mut self, mode: u8, anchor: &str) {
        if self.away() || self.shelves.is_empty() { return; }
        match mode {
            10 => {
                if let Some(rest) = anchor.strip_prefix("layer:") {
                    if let Some((plug, name)) = rest.split_once(':') {
                        if let Some(l) = self.layers.iter_mut().find(|l| l.deep && l.plug == plug && l.name == name) {
                            l.selected = !l.selected;
                            l.dirty = true;
                        }
                        self.layer_draw();
                    }
                } else if let Some(c) = self.shelves.iter_mut().find(|c| c.name == anchor) {
                    c.selected = !c.selected;
                    c.dirty = true;
                    self.shelf_draw();
                }
                return;
            }
            11 => {
                for c in &mut self.shelves { c.selected = true; c.dirty = true; }
                for l in &mut self.layers { if l.deep && l.surf.shown.get() { l.selected = true; l.dirty = true; } }
                self.shelf_draw();
                self.layer_draw();
                return;
            }
            12 => {
                for c in &mut self.shelves { if c.selected { c.selected = false; c.dirty = true; } }
                for l in &mut self.layers { if l.selected { l.selected = false; l.dirty = true; } }
                self.shelf_draw();
                self.layer_draw();
                return;
            }
            _ => {}
        }
        let s = self.scale;
        let m = metrics(self.cfg.shelf_icon);
        let sw = (self.screen.right - self.screen.left) as f32 / s;
        let sh = (self.screen.bottom - self.screen.top) as f32 / s;
        let top_y = (self.cfg.bar_top() + 18.0).max(46.0);
        let bot_limit = (sh - self.floor(false) - 18.0).max(top_y + 200.0);
        const COL_GAP: f32 = 16.0;
        const ROW_GAP: f32 = 12.0;

        let card_h = |name: &str| -> f32 {
            self.cfg.groups.iter().find(|g| g.name == name)
                .map(|g| card_height(g.items.len(), g.fold, m).0)
                .unwrap_or(HEAD_H)
        };

        if (3..=8).contains(&mode) {
            // 统一收集所有已选中的桌面分组卡片 + 已选中的桌面小组件（如 AI 用量）
            // kind: false = shelf card, true = desktop layer
            let mut sel: Vec<(bool, usize, f32, f32, f32, f32)> = self.shelves.iter().enumerate()
                .filter(|(_, c)| c.selected)
                .map(|(i, c)| (false, i, c.at.0, c.at.1, m.card_w, card_h(&c.name)))
                .collect();
            for (i, l) in self.layers.iter().enumerate() {
                if l.deep && l.selected && l.surf.shown.get() && l.size.0 > 10.0 && l.size.1 > 10.0 {
                    sel.push((true, i, l.at.0, l.at.1, l.size.0, l.size.1));
                }
            }
            if sel.len() < 2 { return; }
            let mut moves: Vec<(bool, usize, f32, f32)> = vec![];
            match mode {
                3 => {
                    let target_x = sel.iter().map(|t| t.2).fold(f32::INFINITY, f32::min);
                    for (is_l, i, _, y, w, h) in sel {
                        let c = clamp_to_displays(self.screen, s, target_x, y, w, h);
                        moves.push((is_l, i, c.0, c.1));
                    }
                }
                4 => {
                    let target_r = sel.iter().map(|t| t.2 + t.4).fold(f32::NEG_INFINITY, f32::max);
                    for (is_l, i, _, y, w, h) in sel {
                        let c = clamp_to_displays(self.screen, s, target_r - w, y, w, h);
                        moves.push((is_l, i, c.0, c.1));
                    }
                }
                5 => {
                    let target_y = sel.iter().map(|t| t.3).fold(f32::INFINITY, f32::min);
                    for (is_l, i, x, _, w, h) in sel {
                        let c = clamp_to_displays(self.screen, s, x, target_y, w, h);
                        moves.push((is_l, i, c.0, c.1));
                    }
                }
                6 => {
                    let target_b = sel.iter().map(|t| t.3 + t.5).fold(f32::NEG_INFINITY, f32::max);
                    for (is_l, i, x, _, w, h) in sel {
                        let c = clamp_to_displays(self.screen, s, x, target_b - h, w, h);
                        moves.push((is_l, i, c.0, c.1));
                    }
                }
                7 => {
                    sel.sort_by(|a, b| a.3.total_cmp(&b.3));
                    let target_x = sel[0].2;
                    let mut y = sel[0].3;
                    for (is_l, i, _, _, w, h) in sel {
                        let c = clamp_to_displays(self.screen, s, target_x, y, w, h);
                        moves.push((is_l, i, c.0, c.1));
                        y = c.1 + h + ROW_GAP;
                    }
                }
                8 => {
                    sel.sort_by(|a, b| a.2.total_cmp(&b.2));
                    let target_y = sel[0].3;
                    let mut x = sel[0].2;
                    for (is_l, i, _, _, w, h) in sel {
                        let c = clamp_to_displays(self.screen, s, x, target_y, w, h);
                        moves.push((is_l, i, c.0, c.1));
                        x = c.0 + w + COL_GAP;
                    }
                }
                _ => {}
            }
            for (is_l, i, nx, ny) in moves {
                if is_l {
                    self.layer_move_to(i, nx, ny);
                } else {
                    self.shelves[i].at = (nx, ny);
                    self.shelves[i].dirty = true;
                }
            }
            save_positions(&self.shelves);
            self.shelf_draw();
            return;
        }

        if mode == 2 {
            let Some(ax) = self.shelves.iter().find(|c| c.name == anchor).map(|c| c.at.0) else { return };
            let mut col: Vec<(usize, f32, f32)> = self.shelves.iter().enumerate()
                .filter(|(_, c)| (c.at.0 - ax).abs() < m.card_w * 0.75)
                .map(|(i, c)| (i, c.at.1, card_h(&c.name)))
                .collect();
            col.sort_by(|a, b| a.1.total_cmp(&b.1));
            if col.is_empty() { return; }
            let mut y = col[0].1.clamp(top_y, bot_limit - HEAD_H);
            for (i, _, h) in col {
                let clamped = clamp_to_displays(self.screen, s, ax, y, m.card_w, h);
                self.shelves[i].at = clamped;
                self.shelves[i].dirty = true;
                y = clamped.1 + h + ROW_GAP;
            }
        } else {
            // 按现有位置分组排序（靠右模式从右往左、从上往下排）
            let mut order: Vec<(usize, f32)> = self.shelves.iter().enumerate()
                .map(|(i, c)| (i, card_h(&c.name)))
                .collect();
            let mut col_idx = 0usize;
            let mut y = top_y;
            for (i, h) in order.drain(..) {
                if y > top_y && y + h > bot_limit {
                    col_idx += 1;
                    y = top_y;
                }
                let x = if mode == 0 {
                    (sw - m.card_w - 20.0 - col_idx as f32 * (m.card_w + COL_GAP)).max(16.0)
                } else {
                    (20.0 + col_idx as f32 * (m.card_w + COL_GAP)).min((sw - m.card_w - 16.0).max(16.0))
                };
                let clamped = clamp_to_displays(self.screen, s, x, y, m.card_w, h);
                self.shelves[i].at = clamped;
                self.shelves[i].dirty = true;
                y = clamped.1 + h + ROW_GAP;
            }
        }
        save_positions(&self.shelves);
        self.shelf_draw();
    }

    /// 滚轮事件：Ctrl+滚轮调图标大小，标题栏上调透明度，内容区滚动图标
    pub fn shelf_wheel(&mut self, h: isize, d: i32) -> bool {
        let Some(k) = self.shelves.iter().position(|c| c.surf.hwnd.0 as isize == h) else { return false };
        let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
        if ctrl {
            let delta = if d > 0 { 4.0 } else { -4.0 };
            let next = (self.cfg.shelf_icon + delta).clamp(24.0, 72.0);
            if (next - self.cfg.shelf_icon).abs() > 0.1 {
                self.cfg.shelf_icon = next;
                self.cfg.save();
                self.shelf_sync();
                self.draw_prefs();
            }
            return true;
        }
        let my = self.shelves[k].mouse.1;
        if my >= 0.0 && my < HEAD_H {
            let delta = if d > 0 { 0.05 } else { -0.05 };
            let next = ((self.cfg.shelf_alpha + delta) * 100.0).round() / 100.0;
            self.cfg.shelf_alpha = next.clamp(0.05, 1.0);
            self.cfg.save();
            self.shelf_redraw();
            self.layer_redraw();
            self.folder_draw_all();
            self.note_draw_all();
            self.draw_prefs();
            return true;
        }
        let c = &mut self.shelves[k];
        if c.max_scroll > 0.0 {
            c.scroll = (c.scroll - d as f32 / 120.0 * 48.0).clamp(0.0, c.max_scroll);
            c.dirty = true;
            self.shelf_draw();
        }
        true
    }

    /// 拖放文件/快捷方式到卡片上：直接加入对应分组
    pub fn shelf_drop(&mut self, h: isize, files: Vec<String>) -> bool {
        let Some(name) = self.shelves.iter().find(|c| c.surf.hwnd.0 as isize == h).map(|c| c.name.clone()) else { return false };
        let mut changed = false;
        for f in files {
            if !f.is_empty() {
                self.cfg.group_put(&name, &f);
                changed = true;
            }
        }
        if changed {
            self.cfg.save();
            self.shelf_sync();
        }
        true
    }

    /// 卡片鼠标交互（move / leave / down / up / cancel）
    pub fn shelf_mouse(&mut self, h: isize, what: &str, b: u8, x: i32, y: i32) -> bool {
        let Some(k) = self.shelves.iter().position(|c| c.surf.hwnd.0 as isize == h) else { return false };
        let s = self.scale;
        let (lx, ly) = (x as f32 / s - 24.0, y as f32 / s - 24.0);
        let (sx, sy) = self.cursor_logical();
        let m = metrics(self.cfg.shelf_icon);

        match what {
            "move" => {
                if self.shelf_drag.is_some() {
                    let mut d = self.shelf_drag.take().unwrap();
                    d.cur = (sx, sy);
                    let just_active = if !d.active && (sx - d.start.0).hypot(sy - d.start.1) > 6.0 {
                        d.active = true;
                        true
                    } else {
                        false
                    };
                    if !d.active {
                        self.shelf_drag = Some(d);
                        return true;
                    }
                    // 首次进入拖拽态时创建半透明浮影窗口（穿透鼠标、跨屏跟随）
                    if d.ghost.is_none() {
                        if let Ok(mut ghost) = Surface::bare(SURF_CLASS, false, s) {
                            ghost.pass();
                            let (gw, gh) = ((m.cell_w + 14.0).ceil(), (m.cell_h + 10.0).ceil());
                            let (pw, ph) = ((gw * s).round() as i32, (gh * s).round() as i32);
                            let px = self.screen.left + ((sx - gw * 0.5) * s).round() as i32;
                            let py = self.screen.top + ((sy - gh * 0.5) * s).round() as i32;
                            ghost.place(px, py, pw, ph);
                            let key = format!("{ICON_PREFIX}{}", d.path);
                            let bmp = self.icons.get(&key, &d.path, 0, 96);
                            let lbl = shorten_label(&d.label, m.label_chars);
                            ghost.draw_a(&self.g, 232, |g| {
                                let box_r = R::new(3.0, 3.0, gw - 6.0, gh - 6.0);
                                let bg = if g.dark { rgba(0x28282C, 0.88) } else { rgba(0xFFFFFF, 0.90) };
                                g.fill(box_r, 12.0, bg);
                                let mut ac = g.accent;
                                ac.a = 0.85;
                                g.stroke(box_r.inset(0.6), 11.4, ac, 1.4);
                                let ic_r = R::new((gw - m.icon) * 0.5, 11.0, m.icon, m.icon);
                                if let Some(bm) = &bmp {
                                    g.image(bm, ic_r, 1.0);
                                } else {
                                    g.fill(ic_r.inset(2.0), 9.0, rgba(0x8E8E93, 0.5));
                                    let ch: String = d.label.chars().take(1).collect();
                                    g.text(&ch, ic_r, (m.icon * 0.42).clamp(12.0, 24.0), true, Al::C, rgba(0xFFFFFF, 0.95));
                                }
                                g.text(&lbl, R::new(6.0, 14.0 + m.icon, gw - 12.0, 20.0), m.font_sz, false, Al::C, g.fg());
                            });
                            d.ghost_sz = (gw, gh);
                            d.ghost = Some(ghost);
                        }
                    } else if let Some(ghost) = d.ghost.as_mut() {
                        let (gw, gh) = d.ghost_sz;
                        let px = self.screen.left + ((sx - gw * 0.5) * s).round() as i32;
                        let py = self.screen.top + ((sy - gh * 0.5) * s).round() as i32;
                        ghost.shift(px, py);
                    }

                    // 查找光标所在的目标卡片与插入位置
                    let prev_over = d.over_card;
                    let prev_ins = d.insert_idx;
                    let mut new_over = None;
                    let mut new_ins = None;
                    let mut scrolled = false;
                    let mut over_idx = None;
                    for (ci, c) in self.shelves.iter().enumerate() {
                        if c.surf.shown.get()
                            && sx >= c.at.0
                            && sx <= c.at.0 + c.size.0
                            && sy >= c.at.1
                            && sy <= c.at.1 + c.size.1
                        {
                            over_idx = Some(ci);
                            break;
                        }
                    }
                    if let Some(ci) = over_idx {
                        new_over = Some(ci);
                        let cname = self.shelves[ci].name.clone();
                        let clx = sx - self.shelves[ci].at.0;
                        let cly = sy - self.shelves[ci].at.1;
                        if let Some(group) = self.cfg.groups.iter().find(|g| g.name == cname) {
                            if !group.fold && cly >= HEAD_H {
                                let c = &mut self.shelves[ci];
                                if c.max_scroll > 0.0 {
                                    let old_s = c.scroll;
                                    if cly < HEAD_H + 22.0 {
                                        c.scroll = (c.scroll - 14.0).max(0.0);
                                    } else if cly > c.size.1 - 22.0 {
                                        c.scroll = (c.scroll + 14.0).min(c.max_scroll);
                                    }
                                    if (c.scroll - old_s).abs() > 0.5 {
                                        scrolled = true;
                                    }
                                }
                                let col = ((clx - PAD) / m.cell_w).floor().clamp(0.0, (COLS - 1) as f32) as usize;
                                let row = ((cly + c.scroll - (HEAD_H + 4.0)) / m.cell_h).floor().max(0.0) as usize;
                                let cell_mid = PAD + col as f32 * m.cell_w + m.cell_w * 0.55;
                                let peers_count = group.items.iter().filter(|it| *it != &d.path).count();
                                let raw = row * COLS + col + usize::from(clx > cell_mid);
                                new_ins = Some(raw.min(peers_count));
                            }
                        }
                    }
                    d.over_card = new_over;
                    d.insert_idx = new_ins;
                    let from_card = d.from_card;
                    self.shelf_drag = Some(d);
                    if just_active || scrolled || prev_over != new_over || prev_ins != new_ins {
                        for idx in [Some(from_card), prev_over, new_over].into_iter().flatten() {
                            if let Some(c) = self.shelves.get_mut(idx) {
                                c.dirty = true;
                            }
                        }
                        self.shelf_draw();
                    }
                    return true;
                }

                let is_dragging = self.shelves[k].down;
                if is_dragging {
                    let (grab, at, size, was_moved) = {
                        let c = &self.shelves[k];
                        (c.grab, c.at, c.size, c.moved)
                    };
                    let mut dx = sx - grab.0;
                    let mut dy = sy - grab.1;
                    let moved = was_moved || ((dx - at.0).abs() + (dy - at.1).abs()) > 3.0;
                    if moved {
                        // 拖动磁吸对齐（按住 Alt 可临时关闭磁吸自由拖动）：自动吸附其他卡片与 AI 用量等桌面小组件的边沿与标准间距
                        let alt_down = unsafe { GetKeyState(windows::Win32::UI::Input::KeyboardAndMouse::VK_MENU.0 as i32) } < 0;
                        if !alt_down {
                            const SNAP: f32 = 22.0;
                            const COL_GAP: f32 = 16.0;
                            const ROW_GAP: f32 = 12.0;
                            let is_sel = self.shelves[k].selected;
                            let mut peers: Vec<(f32, f32, f32, f32)> = self.shelves.iter().enumerate()
                                .filter(|(i, p)| *i != k && !(is_sel && p.selected))
                                .map(|(_, p)| (p.at.0, p.at.1, p.size.0, p.size.1))
                                .collect();
                            for l in &self.layers {
                                if l.deep && l.surf.shown.get() && l.size.0 > 10.0 && l.size.1 > 10.0 {
                                    peers.push((l.at.0, l.at.1, l.size.0, l.size.1));
                                }
                            }
                            let (mut best_x, mut best_dx) = (dx, SNAP + 1.0);
                            let (mut best_y, mut best_dy) = (dy, SNAP + 1.0);
                            for (ox, oy, ow, oh) in peers {
                                for cand in [ox, ox + ow - size.0, ox + ow + COL_GAP, ox - size.0 - COL_GAP] {
                                    let d = (dx - cand).abs();
                                    if d < best_dx { best_dx = d; best_x = cand; }
                                }
                                for cand in [oy, oy + oh - size.1, oy + oh + ROW_GAP, oy - size.1 - ROW_GAP] {
                                    let d = (dy - cand).abs();
                                    if d < best_dy { best_dy = d; best_y = cand; }
                                }
                            }
                            if best_dx <= SNAP { dx = best_x; }
                            if best_dy <= SNAP { dy = best_y; }
                        }
                        let (nx, ny) = clamp_to_displays(self.screen, s, dx, dy, size.0, size.1);
                        let (step_x, step_y) = (nx - at.0, ny - at.1);
                        let is_sel = self.shelves[k].selected;
                        let sp = (24.0 * s).round() as i32;
                        {
                            let c = &mut self.shelves[k];
                            c.moved = true;
                            c.at = (nx, ny);
                            let px = self.screen.left + (nx * s).round() as i32;
                            let py = self.screen.top + (ny * s).round() as i32;
                            c.surf.shift(px - sp, py - sp);
                        }
                        // 如果拖动的是已多选卡片，其余已选卡片和已选桌面组件（如 AI 用量）同步编组跟随移动
                        if is_sel && (step_x.abs() > 0.01 || step_y.abs() > 0.01) {
                            let scr = self.screen;
                            for (i, c) in self.shelves.iter_mut().enumerate() {
                                if i != k && c.selected {
                                    let (cx, cy) = clamp_to_displays(scr, s, c.at.0 + step_x, c.at.1 + step_y, c.size.0, c.size.1);
                                    c.at = (cx, cy);
                                    let px = scr.left + (cx * s).round() as i32;
                                    let py = scr.top + (cy * s).round() as i32;
                                    c.surf.shift(px - sp, py - sp);
                                }
                            }
                            let l_moves: Vec<(usize, f32, f32)> = self.layers.iter().enumerate()
                                .filter(|(_, l)| l.deep && l.selected && l.surf.shown.get())
                                .map(|(i, l)| {
                                    let (cx, cy) = clamp_to_displays(scr, s, l.at.0 + step_x, l.at.1 + step_y, l.size.0, l.size.1);
                                    (i, cx, cy)
                                }).collect();
                            for (i, cx, cy) in l_moves {
                                self.layer_move_to(i, cx, cy);
                            }
                        }
                        return true;
                    }
                }
                let c = &mut self.shelves[k];
                let prev = c.mouse;
                c.mouse = (lx, ly);
                if (prev.0 - lx).abs() > 0.5 || (prev.1 - ly).abs() > 0.5 {
                    c.dirty = true;
                    self.shelf_draw();
                }
                true
            }
            "leave" => {
                if self.shelf_drag.is_some() { return true; }
                let c = &mut self.shelves[k];
                if c.down { return true; }
                c.mouse = (-1.0, -1.0);
                c.dirty = true;
                self.shelf_draw();
                true
            }
            "down" => {
                let hit = self.shelves[k].hit_at(lx, ly).cloned();
                self.shelves[k].mouse = (lx, ly);
                if b == 0 {
                    match hit {
                        Some(HitKind::Header) | None => {
                            let c = &mut self.shelves[k];
                            c.down = true;
                            c.moved = false;
                            c.grab = (sx - c.at.0, sy - c.at.1);
                            unsafe { SetCapture(c.surf.hwnd); }
                        }
                        Some(HitKind::Item(path)) => {
                            let from_group = self.shelves[k].name.clone();
                            let hwnd = self.shelves[k].surf.hwnd;
                            self.shelf_drag = Some(ShelfDrag {
                                from_card: k,
                                from_group,
                                label: display_name(&path),
                                path,
                                start: (sx, sy),
                                cur: (sx, sy),
                                active: false,
                                over_card: None,
                                insert_idx: None,
                                ghost: None,
                                ghost_sz: (0.0, 0.0),
                            });
                            unsafe { SetCapture(hwnd); }
                        }
                        _ => {}
                    }
                }
                true
            }
            "cancel" => {
                if self.shelf_drag_cancel() { return true; }
                let c = &mut self.shelves[k];
                if c.down {
                    c.down = false;
                    c.moved = false;
                    unsafe { let _ = ReleaseCapture(); }
                }
                true
            }
            "up" => {
                if let Some(d) = self.shelf_drag.take() {
                    unsafe { let _ = ReleaseCapture(); }
                    drop(d.ghost);
                    if !d.active {
                        tasks::launch(&d.path, "");
                        return true;
                    }
                    if let Some(ci) = d.over_card {
                        if let Some(dst_group) = self.shelves.get(ci).map(|c| c.name.clone()) {
                            let peers: Vec<String> = self
                                .cfg
                                .groups
                                .iter()
                                .find(|g| g.name == dst_group)
                                .map(|g| g.items.iter().filter(|it| *it != &d.path).cloned().collect())
                                .unwrap_or_default();
                            if self.cfg.group_transfer_item(&d.from_group, &dst_group, &d.path, &peers, d.insert_idx) {
                                self.cfg.save();
                                self.shelf_sync();
                                return true;
                            }
                        }
                    }
                    self.shelf_redraw();
                    return true;
                }

                let was_down = self.shelves[k].down;
                let was_moved = self.shelves[k].moved;
                self.shelves[k].down = false;
                self.shelves[k].moved = false;
                if was_down {
                    unsafe { let _ = ReleaseCapture(); }
                    if was_moved {
                        save_positions(&self.shelves);
                        return true;
                    }
                    // Ctrl + 单击标题栏：加入/取消多选，用于选取后对齐
                    let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
                    if ctrl && b == 0 {
                        self.shelves[k].selected = !self.shelves[k].selected;
                        self.shelves[k].dirty = true;
                        self.shelf_draw();
                        return true;
                    }
                }
                let gname = self.shelves[k].name.clone();
                let hit = self.shelves[k].hit_at(lx, ly).cloned();
                if b == 0 {
                    match hit {
                        Some(HitKind::MinusAlpha) => {
                            let next = ((self.cfg.shelf_alpha - 0.10) * 100.0).round() / 100.0;
                            self.cfg.shelf_alpha = next.clamp(0.05, 1.0);
                            self.cfg.save();
                            self.shelf_redraw();
                            self.layer_redraw();
                            self.folder_draw_all();
                            self.note_draw_all();
                            self.draw_prefs();
                        }
                        Some(HitKind::PlusAlpha) => {
                            let next = ((self.cfg.shelf_alpha + 0.10) * 100.0).round() / 100.0;
                            self.cfg.shelf_alpha = next.clamp(0.05, 1.0);
                            self.cfg.save();
                            self.shelf_redraw();
                            self.layer_redraw();
                            self.folder_draw_all();
                            self.note_draw_all();
                            self.draw_prefs();
                        }
                        Some(HitKind::ToggleFold) => {
                            let old_info = self.shelves.get(k).and_then(|c| {
                                self.cfg.groups.iter().find(|g| g.name == gname).map(|g| {
                                    (c.at, card_height(g.items.len(), g.fold, m).0)
                                })
                            });
                            if self.cfg.group_toggle_fold(&gname) {
                                // 展开/折叠时统一避让同列下方的分组卡片、文件夹传送框与便利贴，防止重叠
                                if let (Some(((ax, ay), old_h)), Some(g)) = (old_info, self.cfg.groups.iter().find(|g| g.name == gname)) {
                                    let new_h = card_height(g.items.len(), g.fold, m).0;
                                    self.desktop_reflow_column(ax, ay, m.card_w, old_h, new_h, Some(k), None);
                                }
                                self.cfg.save();
                                self.shelf_sync();
                            }
                        }
                        Some(HitKind::Item(path)) => {
                            tasks::launch(&path, "");
                        }
                        Some(HitKind::DeleteItem(path)) => {
                            self.cfg.group_take(&gname, &path);
                            self.cfg.save();
                            self.shelf_sync();
                        }
                        _ => {}
                    }
                } else if b == 1 {
                    let menu = match hit {
                        Some(HitKind::Item(path)) => {
                            let nm = display_name(&path);
                            let mut v = vec![
                                mi("打开", Act::Launch(path.clone(), String::new())),
                                mi("固定到 Dock", Act::PinApp(nm, path.clone())),
                                mi("在资源管理器中显示", Act::Launch("explorer.exe".into(), format!("/select,\"{path}\""))),
                            ];
                            let others: Vec<String> = self
                                .cfg
                                .groups
                                .iter()
                                .filter(|g| g.name != gname)
                                .map(|g| g.name.clone())
                                .collect();
                            if !others.is_empty() {
                                v.push(sep());
                                for other in others {
                                    v.push(mi(&format!("移到「{other}」"), Act::ShelfMove(gname.clone(), other, path.clone())));
                                }
                            }
                            v.push(sep());
                            v.push(mi("从此分组移除", Act::ShelfRemove(gname, path)));
                            v
                        }
                        _ => {
                            let is_fold = self.cfg.groups.iter().find(|g| g.name == gname).is_some_and(|g| g.fold);
                            let is_sel = self.shelves[k].selected;
                            let sel_cnt = self.shelves.iter().filter(|c| c.selected).count()
                                + self.layers.iter().filter(|l| l.deep && l.selected).count();
                            let mut v = vec![
                                mi(if is_fold { "展开此分组" } else { "折叠此分组" }, Act::Group(crate::launcher::Do::Fold(gname.clone()))),
                                sep(),
                                mi(
                                    if is_sel { "取消选中此卡片 (Ctrl+点标题栏)" } else { "选中此卡片用于对齐 (Ctrl+点标题栏)" },
                                    Act::ShelfAlign(10, gname.clone()),
                                ).check(is_sel),
                            ];
                            if sel_cnt >= 2 {
                                v.extend([
                                    mi(&format!("已选 {sel_cnt} 张：左对齐"), Act::ShelfAlign(3, gname.clone())),
                                    mi(&format!("已选 {sel_cnt} 张：右对齐"), Act::ShelfAlign(4, gname.clone())),
                                    mi(&format!("已选 {sel_cnt} 张：顶对齐"), Act::ShelfAlign(5, gname.clone())),
                                    mi(&format!("已选 {sel_cnt} 张：底对齐"), Act::ShelfAlign(6, gname.clone())),
                                    mi(&format!("已选 {sel_cnt} 张：纵向等距排齐"), Act::ShelfAlign(7, gname.clone())),
                                    mi(&format!("已选 {sel_cnt} 张：横向等距排齐"), Act::ShelfAlign(8, gname.clone())),
                                ]);
                            }
                            if sel_cnt > 0 {
                                v.push(mi("取消多选", Act::ShelfAlign(12, gname.clone())));
                            }
                            v.push(mi("全选所有卡片", Act::ShelfAlign(11, gname.clone())));
                            v.extend([
                                sep(),
                                mi("一键对齐：当前列整齐排列", Act::ShelfAlign(2, gname.clone())),
                                mi("一键对齐：全部卡片靠右排齐", Act::ShelfAlign(0, gname.clone())),
                                mi("一键对齐：全部卡片靠左排齐", Act::ShelfAlign(1, gname)),
                                sep(),
                                mi("一键智能分类桌面（补充新增）", Act::ShelfAutoClassify(false)),
                                mi("重新智能分类全部桌面", Act::ShelfAutoClassify(true)),
                                sep(),
                                mi("图标大小 28 px (紧凑)", Act::SetNum("shelf_icon", 28.0)).check((self.cfg.shelf_icon - 28.0).abs() < 4.0),
                                mi("图标大小 38 px (标准)", Act::SetNum("shelf_icon", 38.0)).check((self.cfg.shelf_icon - 38.0).abs() < 4.0),
                                mi("图标大小 48 px (大)", Act::SetNum("shelf_icon", 48.0)).check((self.cfg.shelf_icon - 48.0).abs() < 4.0),
                                mi("图标大小 60 px (超大)", Act::SetNum("shelf_icon", 60.0)).check((self.cfg.shelf_icon - 60.0).abs() < 4.0),
                                sep(),
                                mi("字体颜色：自动（跟随主题）", Act::ShelfInk(u32::MAX)).check(self.cfg.shelf_ink_auto),
                                mi("字体颜色：纯黑 (#111116)", Act::ShelfInk(0x111116)).check(!self.cfg.shelf_ink_auto && self.cfg.shelf_ink == 0x111116),
                                mi("字体颜色：纯白 (#FFFFFF)", Act::ShelfInk(0xFFFFFF)).check(!self.cfg.shelf_ink_auto && self.cfg.shelf_ink == 0xFFFFFF),
                                mi("字体颜色：蔚蓝 (#0A84FF)", Act::ShelfInk(0x0A84FF)).check(!self.cfg.shelf_ink_auto && self.cfg.shelf_ink == 0x0A84FF),
                                mi("字体颜色：樱粉 (#FF375F)", Act::ShelfInk(0xFF375F)).check(!self.cfg.shelf_ink_auto && self.cfg.shelf_ink == 0xFF375F),
                                mi("字体颜色：暖橙 (#FF9500)", Act::ShelfInk(0xFF9500)).check(!self.cfg.shelf_ink_auto && self.cfg.shelf_ink == 0xFF9500),
                                mi("字体颜色：翡翠绿 (#28CD41)", Act::ShelfInk(0x28CD41)).check(!self.cfg.shelf_ink_auto && self.cfg.shelf_ink == 0x28CD41),
                                sep(),
                                mi("玻璃底色：自动（跟随主题）", Act::GlassTint(u32::MAX)).check(self.cfg.glass_tint_auto),
                                mi("玻璃底色：深墨黑 (#121318)", Act::GlassTint(0x121318)).check(!self.cfg.glass_tint_auto && self.cfg.glass_tint == 0x121318),
                                mi("玻璃底色：冰霜白 (#F5F7FA)", Act::GlassTint(0xF5F7FA)).check(!self.cfg.glass_tint_auto && self.cfg.glass_tint == 0xF5F7FA),
                                mi("玻璃底色：晴空蓝 (#2A7FFF)", Act::GlassTint(0x2A7FFF)).check(!self.cfg.glass_tint_auto && self.cfg.glass_tint == 0x2A7FFF),
                                mi("玻璃底色：樱花粉 (#F46B9C)", Act::GlassTint(0xF46B9C)).check(!self.cfg.glass_tint_auto && self.cfg.glass_tint == 0xF46B9C),
                                mi("玻璃底色：薰衣草 (#9D6BFF)", Act::GlassTint(0x9D6BFF)).check(!self.cfg.glass_tint_auto && self.cfg.glass_tint == 0x9D6BFF),
                                sep(),
                                mi("桌面卡片透明度 25% (极透)", Act::SetNum("shelf_alpha", 0.25)).check((self.cfg.shelf_alpha - 0.25).abs() < 0.04),
                                mi("桌面卡片透明度 45% (轻透)", Act::SetNum("shelf_alpha", 0.45)).check((self.cfg.shelf_alpha - 0.45).abs() < 0.04),
                                mi("桌面卡片透明度 65% (标准)", Act::SetNum("shelf_alpha", 0.65)).check((self.cfg.shelf_alpha - 0.65).abs() < 0.04),
                                mi("桌面卡片透明度 85% (磨砂)", Act::SetNum("shelf_alpha", 0.85)).check((self.cfg.shelf_alpha - 0.85).abs() < 0.04),
                                sep(),
                                mi("Dock 透明度 35%", Act::SetNum("alpha", 0.35)).check((self.cfg.alpha - 0.35).abs() < 0.04),
                                mi("Dock 透明度 55%", Act::SetNum("alpha", 0.55)).check((self.cfg.alpha - 0.55).abs() < 0.04),
                                mi("Dock 透明度 75%", Act::SetNum("alpha", 0.75)).check((self.cfg.alpha - 0.75).abs() < 0.04),
                                sep(),
                                mi("打开外观与透明度设置", Act::Goto(0)),
                                mi("隐藏桌面分组卡片", Act::Toggle("shelf")),
                            ]);
                            v
                        }
                    };
                    self.open_menu_at_cursor(menu);
                }
                true
            }
            _ => false,
        }
    }
}
