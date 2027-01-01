//! Offline, no keyboard hook, desktop takeover or activation of real applications.
//! cargo test --release switcher_profile -- --ignored --nocapture --test-threads=1
use super::*;
use std::time::Duration;
use windows::Win32::System::{ProcessStatus::*, Threading::*};

fn cpu() -> u64 {
    unsafe {
        let mut t = [FILETIME::default(); 4];
        let [a, b, k, u] = &mut t;
        GetProcessTimes(GetCurrentProcess(), a, b, k, u).unwrap();
        let v = |t: &FILETIME| (t.dwHighDateTime as u64) << 32 | t.dwLowDateTime as u64;
        v(k) + v(u)
    }
}

fn io() -> IO_COUNTERS {
    let mut io = IO_COUNTERS::default();
    unsafe {
        GetProcessIoCounters(GetCurrentProcess(), &mut io).unwrap();
    }
    io
}

fn sample(a: &App, stage: &str) {
    std::thread::sleep(Duration::from_millis(150));
    unsafe {
        let mut m = PROCESS_MEMORY_COUNTERS_EX::default();
        let mut handles = 0;
        let p = GetCurrentProcess();
        GetProcessMemoryInfo(p, &mut m as *mut _ as _, size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32).unwrap();
        GetProcessHandleCount(p, &mut handles).unwrap();
        let gpu = a.g.test_gpu_bytes().map(|(l, n)| (l / 1024, n / 1024));
        println!(
            "RES {stage} private_KiB={} ws_KiB={} handles={handles} gdi={} user={} gpu_KiB={gpu:?} shots={}",
            m.PrivateUsage / 1024,
            m.WorkingSetSize / 1024,
            GetGuiResources(p, GR_GDIOBJECTS),
            GetGuiResources(p, GR_USEROBJECTS),
            a.switcher.cache.shot_bmps.borrow().len()
        );
    }
}

fn measure(name: &str, n: usize, runs: usize, mut f: impl FnMut(usize)) {
    for i in 0..10 {
        f(i);
    }
    let mut t = Vec::with_capacity(runs);
    let before = io();
    let start = cpu();
    for i in 0..runs {
        let now = Instant::now();
        f(i);
        t.push(now.elapsed().as_secs_f64() * 1e6);
    }
    let cost = (cpu() - start) as f64 / 10.0 / runs as f64;
    let after = io();
    t.sort_by(f64::total_cmp);
    println!(
        "TIME {name} {n} {runs} p50_us={:.2} p95_us={:.2} cpu_us={cost:.2} read={} write={}",
        t[runs / 2],
        t[runs * 95 / 100],
        after.ReadTransferCount - before.ReadTransferCount,
        after.WriteTransferCount - before.WriteTransferCount
    );
}

fn window(minimized: bool) -> HWND {
    let style = if minimized { WS_POPUP | WS_MINIMIZE } else { WS_POPUP };
    unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            crate::SURF_CLASS,
            w!("Test"),
            style,
            0,
            0,
            640,
            400,
            None,
            None,
            None,
            None,
        )
        .unwrap()
    }
}

fn open(a: &mut App) {
    a.switcher.items = a.collect_win_cards(false, 0, 0, &[]).0;
    a.switcher.sel = 1;
    a.switcher.want_hits.set(true);
    let mut p = a
        .switcher_cache
        .take()
        .unwrap_or_else(|| Popup::new(Kind::Switcher, a.switcher_surface().unwrap(), At::Center));
    p.scroll = 0.;
    p.min = false;
    p.fade.snap();
    // Exercise the real draw path, but never call ShowWindow or change focus.
    p.surf.shown.set(true);
    a.pop = Some(p);
    a.switcher_ensure_visible();
    a.draw_pop();
    assert!(a.pop.is_some());
}

fn close(a: &mut App) {
    a.switcher_clear_state();
    let p = a.pop.take().unwrap();
    a.stash_switcher(p);
}

fn frame(a: &App, name: &str) {
    let p = a.pop.as_ref().unwrap();
    let (w, h) = (p.surf.w, p.surf.h);
    let px = p.surf.test_pixels();
    assert!(px.iter().any(|v| *v != 0));
    let mut hash = std::hash::DefaultHasher::new();
    use std::hash::{Hash, Hasher};
    px.hash(&mut hash);
    println!("FRAME {name} {w}x{h} {:016x} hits={}", hash.finish(), p.hits.len());
    if let Some(dir) = std::env::var_os("SWITCHER_FRAMES") {
        std::fs::write(std::path::PathBuf::from(dir).join(format!("{name}-{w}x{h}.bgra")), px).unwrap();
    }
}

fn init_bench() -> (App, [HWND; 3]) {
    unsafe extern "system" fn plain(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        DefWindowProcW(h, msg, wp, lp)
    }
    unsafe {
        windows::Win32::System::Ole::OleInitialize(None).unwrap();
        for name in [crate::SURF_CLASS, crate::GLASS_CLASS, crate::CTL_CLASS] {
            let wc = WNDCLASSW {
                lpfnWndProc: Some(plain),
                hInstance: GetModuleHandleW(None).unwrap().into(),
                lpszClassName: name,
                ..Default::default()
            };
            assert_ne!(RegisterClassW(&wc), 0);
        }
    }
    crate::lang::set(0);
    let (ctl, top, bot) = (window(false), window(false), window(false));
    let mut cfg = Config::default();
    cfg.alt_tab = true;
    cfg.panel_style = 2;
    let mut a = App::build_views(ctl, top, bot, cfg, Default::default()).unwrap();
    // Keep the timed workload on a single fixed display, then exercise secondary views separately.
    a.rest.clear();
    a.mask();
    a.screen = RECT {
        left: 0,
        top: 0,
        right: 2560,
        bottom: 1600,
    };
    a.scale = 1.25;
    println!("backend={} scale={} glass={}", a.g.kind, a.scale, a.g.has_glass());
    (a, [ctl, top, bot])
}

#[test]
#[ignore = "uses hidden Windows fixtures and process-wide display state, run in a separate test process"]
fn display_power_pauses_frames_and_respects_capture_settings_on_wake() {
    let (mut a, controls) = init_bench();
    let watch = crate::display_power::watch(a.ctl).expect("register session display notifications");
    // Exercise the real event handler without installing hooks or changing monitor power.
    a.cfg.genie = false;
    a.cfg.wobble = false;
    a.cfg.game_mode = false;
    a.dock.dirty = true;
    assert!(a.animating());
    a.handle(Ev::DisplayOff(true));
    assert_eq!(a.capture_paused, Some(true));
    assert!(!a.animating() && !a.fx_ok());
    a.dock.dirty = false;
    a.bar.dirty = false;
    a.handle(Ev::DisplayOff(true));
    assert!(!a.dock.dirty && !a.bar.dirty);
    a.handle(Ev::DisplayOff(false));
    assert!(a.animating() && a.dock.dirty && a.bar.dirty);
    assert_eq!(a.capture_paused, Some(false));
    a.handle(Ev::DisplayOff(true));
    a.cfg.recording_mode = true;
    a.handle(Ev::DisplayOff(false));
    assert!(a.animating());
    assert_eq!(a.capture_paused, Some(true));
    drop(watch);
    drop(a);
    for h in controls { unsafe { let _ = DestroyWindow(h); } }
}

#[test]
#[ignore = "uses hidden Windows fixtures and Direct2D, run in a separate test process"]
fn dock_and_switcher_request_dwm_even_with_cached_frames() {
    let (mut a, controls) = init_bench();
    let key = String::from(r"C:\Test\example.exe");
    let windows = [window(false), window(true), window(true)];
    let mut expected = vec![];
    for (i, h) in windows.iter().enumerate() {
        let hwnd = h.0 as isize;
        a.wins.push(Win {
            hwnd, title: format!("Window {i}"), mon: a.mon, key: key.clone(),
            exe: key.clone(), ..Default::default()
        });
        expected.push((hwnd, i != 0));
        if i == 1 { tasks::seed_preview(hwnd, 320, 200, vec![240; 320 * 200 * 4]); }
    }
    expected.sort_unstable();
    a.icons.map.borrow_mut().insert(key.clone(), a.g.bitmap(64, &[240; 64 * 64 * 4]));
    let mut p = Popup::new(Kind::Preview(key), a.switcher_surface().unwrap(), At::Center);
    let dock = p.surf.hwnd;
    p.surf.shown.set(true);
    p.fade.snap();
    a.pop = Some(p);
    a.draw_pop();
    assert_eq!(crate::preview::card_sources(dock), expected);
    a.pop = None;
    assert!(crate::preview::card_sources(dock).is_empty());

    open(&mut a);
    let switcher = a.pop.as_ref().unwrap().surf.hwnd;
    assert_eq!(crate::preview::card_sources(switcher), expected);
    assert!(a.switcher.cache.shot_bmps.borrow()[&(windows[1].0 as isize)].is_some());
    close(&mut a);
    assert!(crate::preview::card_sources(switcher).is_empty());
    drop(a);
    tasks::clear_shots();
    for h in windows.into_iter().chain(controls) { unsafe { let _ = DestroyWindow(h); } }
}

#[test]
#[ignore = "uses offscreen Windows fixtures and Direct2D, run in a separate test process"]
fn island_above_top_dock_and_fullscreen_input() {
    let (mut a, controls) = init_bench();
    a.screen = RECT { left: -27000, top: -27000, right: -24440, bottom: -25400 };
    a.game.active = true; // 直接落到目标尺寸，不依赖系统动画和刷新率。
    a.cfg.dock_pos = 3;
    a.cfg.autohide = false;
    a.plugins.list.push(crate::plugin::test_plugin("island", "place=island\nopt_avoid=1"));
    a.island = Some(crate::island::Island::new(a.scale, None).unwrap());
    a.island_update();
    a.layout_dock();
    a.draw_dock();
    let dock_above = |a: &App| {
        let s = &a.island.as_ref().unwrap().surf;
        s.covered_by(s.bounds(), |h| h != a.dock.surf.hwnd)
    };
    // 先显示细线，后显示 Dock。展开才发生重叠，不依靠自动隐藏或定时修复。
    a.island_up(0, 2, 2);
    let i = a.island.as_ref().unwrap();
    assert!(i.open && gfx::overlaps(i.surf.bounds(), a.dock.surf.bounds()));
    assert!(!dock_above(&a));
    a.dock.surf.raise();
    assert!(dock_above(&a));
    a.dock.surf.show(false);
    a.draw_dock();
    assert!(!dock_above(&a));

    let transparent = |a: &App| unsafe {
        GetWindowLongW(a.island.as_ref().unwrap().surf.hwnd, GWL_EXSTYLE) as u32 & WS_EX_TRANSPARENT.0 != 0
    };
    a.full = true;
    a.island_full_changed();
    assert!(transparent(&a));
    a.cfg.isle_fullscreen = true;
    a.island_full_changed();
    assert!(!transparent(&a));
    let i = a.island.as_mut().unwrap();
    assert!(!i.open && i.surf.shown.get());
    let line_height = i.surf.h;
    i.mouse = Some((10., 2.));
    a.island_settle();
    let i = a.island.as_ref().unwrap();
    assert!(i.open && i.surf.h > line_height);
    a.island_leave();
    a.island_settle();
    let i = a.island.as_ref().unwrap();
    assert!(!i.open && i.surf.h == line_height);
    drop(a);
    for h in controls { unsafe { let _ = DestroyWindow(h); } }
}

#[test]
#[ignore = "uses hidden Windows fixtures and Direct2D, run in a separate test process"]
fn dock_preview_profile() {
    let (mut a, controls) = init_bench();
    let key = String::from(r"C:\Test\example.exe");
    let windows = [(); 6].map(|_| window(true));
    let seed = |h: HWND, value| tasks::seed_preview(h.0 as isize, 448, 252, vec![value; 448 * 252 * 4]);
    for (i, &h) in windows.iter().enumerate() {
        a.wins.push(Win {
            hwnd: h.0 as isize, title: format!("Window {i}"), mon: a.mon, key: key.clone(),
            exe: key.clone(), ..Default::default()
        });
        seed(h, 255);
    }
    a.icons.map.borrow_mut().insert(key.clone(), a.g.bitmap(64, &[240; 64 * 64 * 4]));
    let mut p = Popup::new(Kind::Preview(key), a.switcher_surface().unwrap(), At::Center);
    p.surf.shown.set(true);
    p.fade.snap();
    a.pop = Some(p);
    // 同一组窗口和像素，强制清空位图模拟每次重传，再测正常重绘。
    measure("dock_upload", 6, 160, |_| { a.clear_preview_bitmaps(); a.draw_pop(); });
    let bitmaps = |a: &App| {
        let cache = a.pop.as_ref().unwrap().preview_bitmaps.borrow();
        assert_eq!(cache.len(), windows.len());
        windows.map(|h| cache[&(h.0 as isize)].as_ref().unwrap().1.clone())
    };
    let initial = bitmaps(&a);
    measure("dock_reuse", 6, 160, |_| a.draw_pop());
    assert_eq!(initial, bitmaps(&a));
    seed(windows[0], 200);
    a.draw_pop();
    let changed = bitmaps(&a);
    assert_ne!(initial[0], changed[0]);
    assert_eq!(initial[1..], changed[1..]);
    tasks::clear_shots();
    a.draw_pop();
    assert!(a.pop.as_ref().unwrap().preview_bitmaps.borrow().is_empty());
    drop(a);
    for h in windows.into_iter().chain(controls) { unsafe { let _ = DestroyWindow(h); } }
}

/// 同一设备、同一批候选，复用同一窗口，切换各种尺寸时验证 DWM 和缓存生命周期。
#[test]
#[ignore = "uses hidden Windows fixtures and Direct2D, run in a separate test process"]
fn switcher_views() {
    use crate::gfx::switcher_handles::{memory, shared_lines, SHARED_TEXT};
    let diagnostics = std::env::var_os("DG_SWITCHER_MEMORY").is_some();
    let pages = std::env::var_os("DG_SWITCHER_PAGES").is_some();
    let sequence = std::env::var("DG_SWITCHER_VIEWS").unwrap_or_else(|_| "0123456".into());
    assert!(!sequence.is_empty() && sequence.bytes().all(|c| matches!(c, b'0'..=b'6')));
    let (mut a, controls) = init_bench();
    let mut windows = Vec::new();
    for i in 0..40 {
        let h = window(i % 2 == 1);
        windows.push(h);
        let hwnd = h.0 as isize;
        let key = format!(r"C:\Test\editor{}.exe", i % 13);
        let tint = [100 + (i * 3) as u8, 90 + (i * 4) as u8, 220, 255];
        a.icons.map.borrow_mut().insert(key.clone(), a.g.bitmap(64, &tint.repeat(64 * 64)));
        a.wins.push(Win { hwnd, title: format!("Project {i} — Document"), mon: a.mon,
            key: key.clone(), exe: key, ..Default::default() });
        if i % 2 == 1 { tasks::seed_preview(hwnd, 320, 200, tint.repeat(320 * 200)); }
    }
    a.tasks.z_order = a.wins.iter().map(|w| w.hwnd).collect();
    a.mru = a.tasks.z_order.clone();
    a.fg = a.mru[0];
    let mut host = None;
    let mut sid = 100_000;
    let shared = shared_lines(&a.g);
    memory("fixture");
    for id in sequence.bytes().map(|c| c - b'0') {
        a.cfg.switcher_view = id;
        let name = crate::switcher::views::NAMES[id as usize];
        measure(&format!("quick_{name}"), 40, 2000, |_| {
            sid += 1;
            a.switcher_step_session(1, sid, true);
            assert!(a.switcher.pending_show && a.switcher.items.is_empty() && a.pop.is_none());
            a.switcher_clear_state();
        });
        open(&mut a);
        if diagnostics { memory("opened"); }
        let p = a.pop.as_ref().unwrap();
        let dst = p.surf.hwnd;
        assert_eq!(*host.get_or_insert(dst), dst);
        if id >= 4 { assert_eq!((p.surf.w, p.surf.h), (2560, 1600)); }
        if id == 3 { assert_eq!(p.surf.x, 0); }
        let check = |a: &App| {
            let p = a.pop.as_ref().unwrap();
            let selected = a.switcher.sel;
            assert!(p.hits.iter().any(|(_, act)| matches!(act, Act::SwitchPick(i) if *i == selected)), "{name} {selected}");
            assert!(p.hits.iter().any(|(_, act)| matches!(act, Act::SwitchClose(i) if *i == selected)));
            let live = crate::preview::card_sources(dst);
            if matches!(id, 1 | 2) {
                assert!(live.is_empty() && a.switcher.cache.shot_bmps.borrow().is_empty());
            } else {
                let item = &a.switcher.items[selected];
                assert!(live.contains(&(item.hwnd, item.iconic)), "{name} {selected}");
                assert!(live.len() <= 24);
            }
            assert!(a.switcher.cache.shot_bmps.borrow().len() <= 24);
        };
        check(&a);
        if std::env::var_os("SWITCHER_FRAMES").is_some() { frame(&a, name); }
        for key in [0x27, 0x23, 0x25, 0x24] { // Right, End, Left, Home
            let start = (pages && key == 0x23).then(Instant::now);
            a.switcher_key(key);
            if let Some(t) = start { println!("FIRST_END {name} us={}", t.elapsed().as_micros()); }
            check(&a);
            if key == 0x23 {
                if diagnostics { memory("end"); }
                if pages && matches!(id, 0 | 5 | 6) { frame(&a, &format!("{name}-end")); }
            }
        }
        if pages && matches!(id, 0 | 5 | 6) {
            measure(&format!("pages_{name}"), 40, 80, |i| a.switcher_key(if i % 2 == 0 { 0x23 } else { 0x24 }));
            check(&a);
        }
        measure(name, 40, 40, |i| a.switcher_step_session(if i % 2 == 0 { 1 } else { -1 }, 0, false));
        sample(&a, name);
        let local = a.pop.as_ref().unwrap().switcher_text.get().unwrap().len();
        if !*SHARED_TEXT {
            assert_eq!(shared_lines(&a.g), shared);
            assert!((1..=96).contains(&local), "{name} leaked layouts between views: {local}");
        }
        if diagnostics {
            println!("CACHE {name} shared={} local={local}", shared_lines(&a.g));
            memory(name);
        }
        if id > 0 {
            a.switcher_wheel(-60);
            assert_eq!(a.switcher.sel, 0);
            a.switcher_wheel(-60);
            assert_eq!(a.switcher.sel, 1);
            check(&a);
        }
        a.switcher_key(0x5A); // Z
        assert!(a.switcher.items.is_empty() && a.pop.as_ref().unwrap().hits.is_empty());
        assert!(crate::preview::card_sources(dst).is_empty());
        if id > 0 { assert!(a.switcher.cache.shot_bmps.borrow().is_empty()); }
        a.switcher_key(0x08);
        check(&a);
        close(&mut a);
        assert!(crate::preview::card_sources(dst).is_empty());
        assert!(a.switcher.cache.shot_bmps.borrow().is_empty() && a.switcher.cache.icon_bmps.borrow().is_empty());
    }
    a.release_switcher_cache();
    assert!(a.switcher_cache.is_none());
    a.g.relax();
    sample(&a, "views_released");
    if diagnostics {
        println!("CACHE views_released shared={} local=0", shared_lines(&a.g));
        memory("views_released");
        trim();
        memory("after_trim");
    }
    drop(a);
    tasks::clear_shots();
    for h in windows.into_iter().chain(controls) { unsafe { let _ = DestroyWindow(h); } }
}

#[test]
#[ignore = "uses a Windows desktop and Direct2D, run in a separate test process"]
fn switcher_profile() {
    let (mut a, [ctl, top, bot]) = init_bench();
    let mut sid = 10_000;
    let mut windows = vec![];
    let icon = a.g.bitmap(64, &[255; 64 * 64 * 4]).unwrap();
    for n in [5, 15, 30, 50, 100] {
        while a.wins.len() < n {
            let i = a.wins.len();
            let h = window(i % 2 == 1);
            windows.push(h);
            let hwnd = h.0 as isize;
            let key = format!("C:\\Program Files\\Test {i}\\example{i}.exe");
            a.wins.push(Win {
                hwnd,
                title: format!("Example {i} — 窗口切换与性能测试"),
                mon: a.mon,
                key: key.clone(),
                exe: key.clone(),
                ..Default::default()
            });
            let mut d = crate::dock::Item::pack(vec![]);
            d.k = crate::dock::K::App;
            d.name = format!("Application {i}");
            d.key = key.clone();
            d.target = key.clone();
            a.icons.map.borrow_mut().insert(key, Some(icon.clone()));
            a.dock.items.push(d);
            if i % 2 == 1 {
                let mut px = vec![255; 448 * 252 * 4];
                for (j, p) in px.chunks_exact_mut(4).enumerate() {
                    p[0] = (j / 448) as u8;
                    p[1] = (i * 2) as u8;
                    p[2] = (j % 448) as u8;
                }
                tasks::seed_preview(hwnd, 448, 252, px);
            }
        }
        a.tasks.z_order = a.wins.iter().map(|w| w.hwnd).rev().collect();
        a.mru = (0..n.min(64)).map(|i| a.wins[(i * 17) % n].hwnd).collect();
        a.fg = a.mru[0];
        measure("quick", n, 2000, |_| {
            sid += 1;
            a.switcher_step_session(1, sid, true);
            assert!(a.switcher.pending_show);
            a.switcher_clear_state();
        });
        open(&mut a);
        measure("sync", n, 500, |_| a.switcher_sync_live());
        close(&mut a);
    }
    sample(&a, "warm");
    measure("open_close", 100, 80, |_| {
        open(&mut a);
        close(&mut a);
    });
    open(&mut a);
    assert_eq!(a.switcher.items.iter().filter(|c| c.iconic).count(), 50);
    frame(&a, "open");
    a.switcher_key(0x27);
    frame(&a, "right");
    a.switcher_mouse_move((1., 1.));
    a.switcher_mouse_move((80., 80.));
    frame(&a, "hover");
    a.switcher_mouse_leave();
    measure("tab", 100, 240, |i| {
        a.switcher_step_session(if i % 2 == 0 { 1 } else { -1 }, 0, false)
    });
    let step = 166.;
    measure("scroll_frame", 100, 144, |i| {
        a.pop.as_mut().unwrap().scroll = step * ((i % 48) as f32 / 24.0 - 1.).abs();
        a.draw_pop();
    });
    for i in 0..18 {
        a.pop.as_mut().unwrap().scroll = step * i as f32;
        a.draw_pop();
    }
    frame(&a, "minimized");
    sample(&a, "page18");
    close(&mut a);
    sample(&a, "closed");
    if std::env::var_os("SWITCHER_STRESS").is_some() {
        measure("repeat", 100, 1000, |_| {
            open(&mut a);
            close(&mut a);
        });
        sample(&a, "repeat");
    }
    a.switcher_cache = None;
    a.g.slim();
    a.g.slim();
    a.g.relax();
    sample(&a, "released");
    let displays = view::displays();
    a.rebuild_rest(&displays);
    assert_eq!(a.rest.len() + 1, displays.len());
    for i in 0..a.rest.len() {
        a.at_view(Some(i), |a| {
            a.switcher_cache = None;
            open(a);
            a.switcher_key(0x27);
            assert_eq!(a.switcher.sel, 2);
            let p = a.pop.as_ref().unwrap();
            assert_eq!(p.surf.scale, a.scale);
            assert!(!p.hits.is_empty());
            println!("secondary {i} scale={} w={} h={}", a.scale, p.surf.w, p.surf.h);
            close(a);
        });
    }
    drop(a);
    tasks::clear_shots();
    unsafe {
        for h in windows.into_iter().chain([ctl, top, bot]) {
            let _ = DestroyWindow(h);
        }
    }
}

#[test]
#[ignore = "uses six hidden Windows fixtures with Direct2D, run each case in isolation"]
fn switcher_handles() {
    use crate::gfx::switcher_handles::snapshot;
    let case = std::env::var("DG_PROBE").unwrap_or("arrows".into());
    println!("probe={case}");
    let (mut a, controls) = init_bench();
    assert_eq!(a.g.kind, RENDER_GPU);
    let mut windows = vec![];
    let icon = a.g.bitmap(64, &[240; 64 * 64 * 4]).unwrap();
    for i in 0..6 {
        let h = window(false);
        let hwnd = h.0 as isize;
        windows.push(h);
        let key = format!("Test{i}");
        a.icons.map.borrow_mut().insert(key.clone(), Some(icon.clone()));
        a.wins.push(Win {
            hwnd,
            mon: a.mon,
            title: format!("Alt+Tab test {}", i + 1),
            exe: key.clone(),
            key,
            ..Default::default()
        });
        tasks::seed_preview(hwnd, 448, 252, vec![240; 448 * 252 * 4]);
    }
    drop(icon);
    a.mru = a.wins.iter().map(|w| w.hwnd).collect();
    a.tasks.z_order = a.mru.clone();
    a.fg = a.mru[0];
    snapshot("before", Some(&a.g));
    for i in 1..=100 {
        a.switcher_step_session(1, i, true);
        assert!(a.switcher.pending_show);
        a.switcher_clear_state();
    }
    snapshot("quick", Some(&a.g));
    if case == "warm" || case == "layered-first" {
        if case == "warm" {
            let mut s = Surface::swift(&a.g, crate::SURF_CLASS, true, a.scale).unwrap();
            assert!(s.direct());
            s.place(0, 0, 1000, 750);
            let paint = |g: &Gfx| {
                g.fill(R::new(20., 20., 760., 560.), 18., rgba(0x123456, 0.9));
                g.text("Settings", R::new(40., 40., 120., 36.), 16., false, Al::L, rgba(0xffffff, 1.));
            };
            assert!(s.draw_hidden(&a.g, 255, paint));
            snapshot("other-first", Some(&a.g));
            s.shown.set(true);
            assert!(s.draw_parts(&a.g, &[R::new(30., 30., 160., 50.)], |g, _, _| paint(g)));
            snapshot("other-dirty", Some(&a.g));
        } else {
            let s = Surface::new(&a.g, crate::SURF_CLASS, true, a.scale).unwrap();
            a.switcher_cache = Some(Popup::new(Kind::Switcher, s, At::Center));
            open(&mut a);
            a.switcher_key(0x27);
            close(&mut a);
            a.switcher_cache = None;
            a.g.slim();
            a.g.slim();
        }
        a.g.relax();
        snapshot("warmed", Some(&a.g));
    }
    if case == "layered" {
        let s = Surface::new(&a.g, crate::SURF_CLASS, true, a.scale).unwrap();
        a.switcher_cache = Some(Popup::new(Kind::Switcher, s, At::Center));
    }
    for i in 1..=101 {
        open(&mut a);
        if i == 1 {
            let s = &a.pop.as_ref().unwrap().surf;
            println!("panel={}x{} direct={}", s.w, s.h, s.direct());
            assert_eq!(s.direct(), case != "layered");
            snapshot("first", Some(&a.g));
        }
        match case.as_str() {
            "arrows" | "warm" | "layered-first" | "layered" | "idle" | "timers" | "timers-control" => {
                a.switcher_key(0x27);
                assert_eq!(a.switcher.sel, 2);
            }
            "redraw" => a.draw_pop(),
            "open" => {}
            _ => panic!("unknown probe {case}"),
        }
        if i == 1 {
            snapshot("second", Some(&a.g));
        }
        close(&mut a);
        if i == 1 {
            snapshot("closed", Some(&a.g));
        }
    }
    let stopped = Instant::now();
    let wait_until = |seconds| std::thread::sleep(Duration::from_secs(seconds).saturating_sub(stopped.elapsed()));
    snapshot("repeat", Some(&a.g));
    if case == "timers" || case == "timers-control" {
        // close() uses stash_switcher (real expiry timer) but skips the generic panel-close timer.
        a.timer(T_TRIM, 5000);
        let mut seen = vec![];
        while stopped.elapsed() < Duration::from_millis(13500) {
            let mut msg = MSG::default();
            unsafe {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let id = msg.wParam.0;
                    if msg.hwnd == a.ctl && msg.message == WM_TIMER && matches!(id, T_TRIM | T_SWITCH_OLD | T_SWITCH_GPU) {
                        let t = Instant::now();
                        if case == "timers-control" && id == T_SWITCH_OLD {
                            // Original expiry handler for paired comparisons in the same binary.
                            a.untimer(T_SWITCH_OLD);
                            a.switcher_cache = None;
                        } else {
                            a.handle(Ev::Timer(id));
                        }
                        println!(
                            "TIMER {id} at={} us={}",
                            stopped.elapsed().as_millis(),
                            t.elapsed().as_micros()
                        );
                        seen.push(id);
                        snapshot(
                            match id {
                                T_TRIM => "trim-cached",
                                T_SWITCH_OLD => "expired",
                                _ => "post-trim",
                            },
                            Some(&a.g),
                        );
                    } else {
                        DispatchMessageW(&msg);
                    }
                }
                MsgWaitForMultipleObjects(None, false, 20, QS_ALLINPUT);
            }
        }
        assert!(a.switcher_cache.is_none());
        let mut want = vec![T_TRIM, T_SWITCH_OLD];
        if case == "timers" {
            want.push(T_SWITCH_GPU);
        }
        assert_eq!(seen, want);
        snapshot("idle", Some(&a.g));
        let t = Instant::now();
        open(&mut a);
        println!("REOPEN us={}", t.elapsed().as_micros());
        frame(&a, "reopen");
        a.switcher_key(0x27);
        assert_eq!(a.switcher.sel, 2);
        frame(&a, "reopen-right");
        close(&mut a);
    }
    // Isolate the normal small-panel order without a foreground window or timer dispatch.
    if case == "idle" {
        wait_until(5);
        a.g.relax();
        snapshot("trim-cached", Some(&a.g));
        wait_until(10);
    }
    a.switcher_cache = None;
    snapshot("released", Some(&a.g));
    if case == "idle" {
        wait_until(13);
        snapshot("idle", Some(&a.g));
        let t = Instant::now();
        a.g.relax();
        println!("post-release Flush+Trim={} us", t.elapsed().as_micros());
        snapshot("trim-after", Some(&a.g));
    }
    a.g.slim();
    a.g.slim();
    a.g.relax();
    snapshot("trim", Some(&a.g));
    if case == "warm" {
        for _ in 0..20 {
            open(&mut a);
            a.switcher_key(0x27);
            close(&mut a);
            a.switcher_cache = None;
            a.g.relax();
        }
        snapshot("recreated", Some(&a.g));
    }
    drop(a);
    tasks::clear_shots();
    unsafe {
        for h in windows.into_iter().chain(controls) {
            let _ = DestroyWindow(h);
        }
    }
    snapshot("app-dropped", None);
}

#[test]
#[ignore = "requires a Windows desktop and hardware GPU, uses real timers on a hidden window"]
fn switcher_cleanup_timers() {
    let (mut a, controls) = init_bench();
    let ctl = a.ctl;
    let scheduled = |id| unsafe { KillTimer(Some(ctl), id).is_ok() };
    let make = |a: &App, direct| {
        let s = if direct {
            a.switcher_surface().unwrap()
        } else {
            Surface::new(&a.g, crate::SURF_CLASS, true, a.scale).unwrap()
        };
        assert_eq!(s.direct(), direct);
        Popup::new(Kind::Switcher, s, At::Center)
    };

    // No cache or a layered fallback must not cause a second graphics trim.
    a.handle(Ev::Timer(T_SWITCH_OLD));
    assert!(!scheduled(T_SWITCH_GPU));
    a.stash_switcher(make(&a, false));
    assert!(a.switcher_cache.is_some());
    a.handle(Ev::Timer(T_SWITCH_OLD));
    assert!(a.switcher_cache.is_none() && !scheduled(T_SWITCH_GPU));

    a.stash_switcher(make(&a, true));
    a.handle(Ev::Timer(T_SWITCH_OLD));
    assert!(a.switcher_cache.is_none() && scheduled(T_SWITCH_GPU));
    a.switcher.pending_show = true;
    a.handle(Ev::Timer(T_SWITCH_GPU));
    assert!(scheduled(T_SWITCH_GPU));
    a.switcher.pending_show = false;
    a.pop = Some(make(&a, true));
    a.handle(Ev::Timer(T_SWITCH_GPU));
    assert!(scheduled(T_SWITCH_GPU));

    // Reopening and closing supersedes an old request. The new expiry must still run.
    let p = a.pop.take().unwrap();
    a.stash_switcher(p);
    a.handle(Ev::Timer(T_SWITCH_GPU));
    assert!(a.switcher_cache.is_some() && !scheduled(T_SWITCH_GPU));
    a.handle(Ev::Timer(T_SWITCH_OLD));
    a.handle(Ev::Timer(T_TRIM));
    assert!(!scheduled(T_SWITCH_GPU) && !scheduled(T_TRIM));
    drop(a);
    unsafe {
        for h in controls {
            let _ = DestroyWindow(h);
        }
    }
}

/// Real compositor check, only samples the center of the two test tiles.
#[test]
#[ignore = "briefly shows two small non-activating test tiles"]
fn switcher_dwm_output() {
    use windows::Win32::Graphics::{Dwm::*, Gdi::*};
    unsafe {
        windows::Win32::System::Ole::OleInitialize(None).unwrap();
        unsafe extern "system" fn plain(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
            DefWindowProcW(h, msg, wp, lp)
        }
        use windows::Win32::UI::HiDpi::*;
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let class = w!("DeskGlazeTestWindow");
        let hi = GetModuleHandleW(None).unwrap().into();
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(plain),
            hInstance: hi,
            lpszClassName: class,
            ..Default::default()
        });
        let g = Gfx::new(0).unwrap();
        let (x, y) = (GetSystemMetrics(SM_CXSCREEN) / 3, GetSystemMetrics(SM_CYSCREEN) / 3);
        let src = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            class,
            w!("Test"),
            WS_POPUP,
            x,
            y,
            80,
            64,
            None,
            None,
            Some(hi),
            None,
        )
        .unwrap();
        let _ = ShowWindow(src, SW_SHOWNOACTIVATE);
        let _ = UpdateWindow(src);
        let mut verified = 0;

        let bounds = R::new(0., 0., 80., 64.);

        for direct in [false, true] {
            let mut dst = if direct {
                Surface::swift(&g, class, false, 1.)
            } else {
                Surface::new(&g, class, false, 1.)
            }
            .unwrap();
            assert_eq!(dst.direct(), direct);
            dst.place(x + 88, y, 80, 64);
            dst.draw(&g, |g| g.fill(bounds, 0., rgba(0x0000ff, 0.8)));
            let handle = DwmRegisterThumbnail(dst.hwnd, src).unwrap();
            let mut t = crate::fade::Thumb::new(handle, src, Default::default());
            let size = t.query_size().unwrap();
            assert!(size.cx > 0 && size.cy > 0);
            assert!(t.update(DWM_THUMBNAIL_PROPERTIES {
                dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_VISIBLE | DWM_TNP_OPACITY,
                rcDestination: RECT {
                    left: 8,
                    top: 8,
                    right: 72,
                    bottom: 56
                },
                opacity: 255,
                fVisible: true.into(),
                ..Default::default()
            }));
            for expected in [0xff00, 0xff] {
                let dc = GetDC(Some(src));
                let brush = CreateSolidBrush(COLORREF(expected));
                FillRect(
                    dc,
                    &RECT {
                        left: 0,
                        top: 0,
                        right: 80,
                        bottom: 64,
                    },
                    brush,
                );
                ReleaseDC(Some(src), dc);
                let _ = DeleteObject(brush.into());
                let _ = SetWindowPos(
                    dst.hwnd,
                    Some(HWND_TOPMOST),
                    x + 88,
                    y,
                    80,
                    64,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
                let mut r1 = RECT::default();
                let mut r2 = RECT::default();
                GetWindowRect(src, &mut r1).unwrap();
                GetWindowRect(dst.hwnd, &mut r2).unwrap();
                let start = Instant::now();
                let (mut from, mut to);
                loop {
                    let mut msg = MSG::default();
                    while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        DispatchMessageW(&msg);
                    }
                    DwmFlush().unwrap();
                    std::thread::sleep(Duration::from_millis(8));
                    if WindowFromPoint(POINT { x: x + 40, y: y + 32 }) != src
                        || WindowFromPoint(POINT { x: x + 128, y: y + 32 }) != dst.hwnd
                    {
                        if start.elapsed() > Duration::from_millis(600) {
                            println!(
                                "occluded direct={direct}, source {r1:?} dst {r2:?} visible {:?} {:?} covered {:?} {:?}",
                                IsWindowVisible(src),
                                IsWindowVisible(dst.hwnd),
                                WindowFromPoint(POINT { x: x + 40, y: y + 32 }) == src,
                                WindowFromPoint(POINT { x: x + 128, y: y + 32 }) == dst.hwnd
                            );
                            from = 0;
                            to = 0;
                            break;
                        }
                        continue;
                    }
                    let dc = GetDC(None);
                    from = GetPixel(dc, x + 40, y + 32).0;
                    to = GetPixel(dc, x + 128, y + 32).0;
                    ReleaseDC(None, dc);
                    if (from == expected && to == from) || start.elapsed() > Duration::from_millis(500) {
                        break;
                    }
                }
                println!("direct={direct} source={from:06x} thumbnail={to:06x}");
                if from == to && from == expected {
                    verified += 1;
                }
            }
        }
        let _ = DestroyWindow(src);
        assert_eq!(verified, 4, "test requires a visible, unlocked desktop");
    }
}
