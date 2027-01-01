//! Native window and gesture diagnostics for the screenshot build.
use super::*;

pub fn stage_for(a: &mut App, k: &str) {
    a.isle = Isle::default();
    match k {
        "pods" | "pods-page" => {
            use bluetooth::headsets::{Battery, Cell, Headset};
            let h = Headset { name: "AirPods Pro 2".into(), id: None, battery: Battery {
                left: Some(Cell { level: 80, charging: false }), right: Some(Cell { level: 60, charging: false }),
                case: Some(Cell { level: 30, charging: true }), single: None,
            }};
            if k == "pods" { a.island_flash(headset::alert(&h)); }
            else {
                a.isle.outs = vec![("a".into(), h.name.clone(), true), ("b".into(), "Speakers".into(), false)];
                a.isle.page = Some(A::Sound);
                if let Some(i) = &mut a.island { i.open = true; }
            }
            a.isle.headset = Some(h);
        }
        "stack" => {
            notify::FAKE.store(true, std::sync::atomic::Ordering::Relaxed);
            a.reset_notices();
            let notes: Vec<_> = ["产品讨论", "文档评审", "设计组"].iter().enumerate().map(|(k,title)| notify::Note {
                id: 101 + k as u32, pid: 0, app: "消息".into(), aumid: "sample.chat".into(),
                title: title.to_string(), body: "新的耳机电量界面已就绪".into(), time:notify::now_filetime()+k as i64,
            }).collect();
            *notify::LIST.lock().unwrap() = notes.clone();
            for n in notes { a.isle_note(&n); }
        }
        "timer" => a.isle_do(Do::Timer(1500)),
        "watch" => a.isle_do(Do::Watch),
        "jobs" => a.isle.jobs = vec![Job { win: 0, name: "示例浏览器".into(), pct: 0.64, state: 2 }, Job { win: 0, name: "示例安装程序".into(), pct: 0.3, state: 8 }],
        "jobexit" => {
            // 用不在任务列表中的控制窗口模拟退到托盘。句柄仍有效，不能靠 IsWindow 清理。
            let hwnd = a.ctl.0 as isize;
            a.wins.push(tasks::Win { hwnd, key: "localsend.exe".into(), title: "LocalSend".into(), mon: a.mon, ..Default::default() });
            a.isle.past.push(("历史".into(), 0, notify::now_filetime(), false));
            let note = tray::heed(hwnd, 65, 8).unwrap();
            a.note(note);
            assert!(a.isle.jobs.iter().any(|j| j.win == hwnd && j.state == 8 && j.pct == 0.));
            a.isle.page = Some(A::Job(0));
            a.island.as_mut().unwrap().open = true;
            a.refresh();
            assert!(!a.isle.jobs.iter().any(|j| j.win == hwnd));
            assert_eq!(a.isle.past.len(), 1);
            tray::TASKS.lock().unwrap().remove(&hwnd);
            config::log("jobexit ok");
        }
        "shelf" => a.isle.shelf = vec!["C:\\示例\\报告.docx".into(), "C:\\示例\\照片.png".into()],
        "mic" => (a.isle.mic, a.isle.cam) = (Some("示例会议".into()), Some("示例会议".into())),
        "msg" => a.say(0xE7F6, 0x64D2FF, "示例蓝牙耳机", "声音已切换到此设备"),
        "all" => { a.isle_do(Do::Timer(300)); a.isle.jobs = vec![Job { win: 0, name: "示例浏览器".into(), pct: 0.64, state: 2 }]; a.isle.shelf = vec!["C:\\示例\\报告.docx".into()]; }
        // 岛的新页面：展开着看
        "many" => { a.isle.shelf = (0..50).map(|i| format!("C:\\示例\\文件 {i}.txt")).collect(); a.isle.pick = a.isle.shelf[40..43].to_vec(); a.isle.page = Some(A::Shelf); }
        "past" => { a.isle.past = (0..7).map(|i| (format!("示例任务 {i}"), 0, notify::now_filetime() - i * 3_000_000_000, i == 1)).collect(); a.isle.page = Some(A::Past); }
        "sound" => { a.isle.outs = vec![("a".into(), "扬声器 (示例声卡)".into(), true), ("b".into(), "示例蓝牙耳机".into(), false)]; a.isle.page = Some(A::Sound); }
        "clips" => { a.isle.clips = ["https://example.com/a", "#0A84FF", "C:\\示例\\报告.docx", "1700000000", "{\"a\":1}", "普通文字", "第七条"].map(|s| Clip::new(s.into())).into(); a.isle.clips[0].pin = true; a.isle.page = Some(A::Clips); }
        "ask" => { a.isle_do(Do::Timer(300)); a.isle_do(Do::Timer(1500)); }
        "weather" => {
            crate::weather::sample(a.isle_option("city"));
            a.isle.page = Some(A::Weather);
            if let Some(i) = &mut a.island { i.open = true; }
        }
        "tools" => a.isle.page = Some(A::Tools),
        "tip" => { a.isle.page = Some(A::Tools); if let Some(i) = &mut a.island { i.open = true; } a.island_flash(Flash::Msg(0xEA8F, 0x0A84FF, "示例聊天：小明".into(), "晚上一起吃饭吗？我订了七点的位置".into(), Some(Act::None))); }
        "drop" => { if let Some(i) = &mut a.island { (i.over, i.aim, i.open) = (Some((3, false)), Some(true), true); } }
        _ => {}
    }
    a.island_update();
}

/// 仅在独立的 --shot 配置下使用。走真实命中测试，不移动系统指针、不操作音频设备。
pub fn click_alert(a: &mut App, action: Do) {
    let i = a.island.as_ref().expect("启用灵动岛");
    let q = i.hits.iter().find(|h| h.1 == action).expect("找不到提示按钮").0;
    let (x,y) = (((q.x+q.w/2.)*a.scale).round() as i32, ((q.y+q.h/2.)*a.scale).round() as i32);
    a.island_down(0,x,y);
    a.island_up(0,x,y);
    match action {
        Do::Dismiss => {
            assert_eq!(notify::LIST.lock().unwrap().len(),3);
            assert!(a.island.as_ref().is_some_and(|i|i.inbox.active()));
        }
        Do::Inbox => assert!(a.isle_reads() && !a.island.as_ref().unwrap().inbox.active()),
        Do::Go => assert!(a.island.as_ref().unwrap().open && a.stage().0 == A::Sound),
        _ => unreachable!(),
    }
}

/// 拿掉真实音频端点，模拟插件换帧和鼠标移出轨道，检查拖动不会中断。
pub fn volume_drag(a: &mut App) {
    let i = a.island.as_ref().unwrap();
    let q = i.hits.iter().find(|h| h.1 == Do::Vol).expect("音量条").0;
    let frame = a.plugins.island_frame().unwrap();
    for source in [plugin::Resource::Volume, plugin::Resource::VolumePercent] {
        assert!(frame.layers.iter().any(|l| l.source == source));
    }
    let rev = frame.rev;
    let scale = a.scale;
    let x = |k: f32| ((q.x + q.w*k)*scale).round() as i32;
    let y = ((q.y + q.h/2.)*scale).round() as i32;
    let audio = a.audio.take();
    let old = a.st.vol.replace((0.8, false));
    a.island_down(0, x(0.8), y);
    a.island_leave();
    a.island_settle();
    for (name, value) in [("low", 0.2), ("high", 0.9), ("zero", 0.)] {
        a.island.as_mut().unwrap().hits.clear();
        a.st.vol = Some((value, false));
        a.island_move(x(value), y + 60);
        let i = a.island.as_ref().unwrap();
        assert!(i.open && i.slide == Some(q));
        assert!((seek_at(q, i.mouse.unwrap().0) - value).abs() < 0.01);
        assert_eq!(a.plugins.island_rev, rev);
        i.surf.save(&config::dir().join(format!("volume-{name}-island.bmp")));
    }
    a.island_up(0, x(0.), y);
    assert!(a.island.as_ref().unwrap().slide.is_none());
    a.st.vol = old;
    a.audio = audio;
    a.island_update();
}

/// 自检：后台查哪些文件不在了。第一次调用去查，之后返回查到几个
pub fn gone_for(a: &mut App, ask: bool) -> usize {
    if ask { a.isle.shelf = vec![std::env::current_exe().unwrap().to_string_lossy().into_owned(), "C:\\没有这个\\文件.txt".into()]; a.isle_probe(); }
    a.isle.gone.len()
}

/// 自检：不碰剪贴板、不碰系统设置，逐条核对岛的操作结果。返回没通过的
pub fn audit(a: &mut App) -> Vec<String> {
    let mut bad = vec![];
    let mut ck = |n: &str, ok: bool| if !ok { bad.push(n.to_string()) };
    let open = |a: &mut App, p: A| { a.isle.keep = true; a.isle.page = Some(p); if let Some(i) = &mut a.island { (i.open, i.flash, i.tip, i.key, i.over) = (true, None, None, false, None); i.wait.clear(); } a.island_update(); };
    // 不等动画，直接到最终大小再画
    let paint = |a: &mut App| { a.island_update(); { let i = a.island.as_mut().unwrap(); i.cur = i.to; } a.island_update(); a.island_draw(); };
    let snap = |a: &App| { let i = a.island.as_ref().unwrap(); (i.open, i.flash.is_some(), i.tip.is_some(), i.wait.len()) };
    let msg = |t: &str| Flash::Msg(0xE716, GREEN, t.into(), String::new(), None);
    a.isle = Isle::default();
    // 展开着：提示不切页、不收起，过后还在原来那页，按钮位置不变
    open(a, A::Tools);
    paint(a);
    // 实际页签位置由 shot 在两次插件回包后比较。这里同步检查状态机。
    a.island_flash(msg("一"));
    paint(a);
    ck("展开时提示在页内", snap(a) == (true, false, true, 0) && a.stage().0 == A::Tools);
    a.isle_flash_end();
    ck("提示过后还展开", snap(a) == (true, false, false, 0) && a.stage().0 == A::Tools && a.isle.keep);
    // 拖进度时先等着，松手才出
    a.island.as_mut().unwrap().drag = Some(R::new(0., 0., 100., 25.));
    a.island_flash(msg("二")); a.island_flash(msg("二")); a.island_flash(Flash::Power(50, true));
    ck("拖动时排队且合并", snap(a) == (true, false, false, 1));
    a.island.as_mut().unwrap().drag = None;
    a.isle_next();
    ck("松手后显示", snap(a) == (true, false, true, 0));
    // 倒计时到了，紧接着来的普通提示等它
    a.isle_flash_end();
    a.isle_tell(msg("到了"), true);
    a.island_flash(msg("普通"));
    ck("要紧的不被盖掉", snap(a).3 == 1 && matches!(&a.island.as_ref().unwrap().tip, Some((Flash::Msg(_, _, t, ..), _)) if t == "到了"));
    a.isle_flash_end();
    ck("之后轮到普通的", snap(a) == (true, false, true, 0));
    // 收起时照旧是胶囊
    open(a, A::Tools);
    a.island.as_mut().unwrap().open = false;
    a.island_flash(msg("三"));
    ck("收起时照旧", snap(a) == (false, true, false, 0));
    // 倒计时不会被误点换掉，暂停的也不会
    a.isle = Isle::default();
    a.isle_do(Do::Timer(300)); a.isle_do(Do::Pause); a.isle_do(Do::Timer(1500));
    ck("先问再换", a.isle.ask == Some(1500) && a.isle.timer.unwrap().1 == 300.0);
    a.isle_do(Do::Add(1500));
    ck("追加", a.isle.ask.is_none() && a.isle.timer.unwrap().1 == 1800.0 && a.isle.left().unwrap() > 1790.0);
    a.isle_do(Do::Timer(600)); a.isle_do(Do::Swap);
    ck("替换", a.isle.timer.unwrap().1 == 600.0);
    a.isle_do(Do::Stop);
    // 文件：51 个只收 50 个并说明；翻到最后一页；单独拿走；清空能撤销
    let v: Vec<String> = (0..51).map(|i| format!("C:\\没有\\{i}.txt")).collect();
    open(a, A::Tools);
    a.isle_drop(v.clone());
    ck("超限有提示", a.isle.shelf.len() == 50 && snap(a).2);
    for _ in 0..9 { a.isle_do(Do::Leaf(true)); }
    paint(a);
    ck("最后一页是最早的", smart::leaf(a.isle.shelf.len(), SHELF_PAGE, a.isle.leaf).0 == (48..50));
    a.isle_do(Do::Mark(3)); a.isle_do(Do::Mark(5));
    ck("只复制勾选的", a.isle_picked() == [v[3].clone(), v[5].clone()]);
    a.isle_do(Do::Unfile(3));
    ck("拿走一个", a.isle.shelf.len() == 49 && a.isle_picked() == [v[5].clone()]);
    a.isle_do(Do::ClearFiles); a.isle_do(Do::Unclear);
    ck("撤销清空", a.isle.shelf.len() == 49);
    open(a, A::Tools);
    a.isle.keep = false;
    a.island.as_mut().unwrap().open = false;
    a.toggle_isle_clips();
    let allowed = a.isle_clips_available();
    ck("仅在允许历史时响应快捷键", snap(a).0 == allowed);
    if allowed {
        ck("快捷键直达剪贴板首页", a.stage().0 == A::Clips && a.isle.leaf == 0);
        a.toggle_isle_clips();
        ck("再次按键收起", !snap(a).0 && a.isle.page.is_none());
    }
    // Respect the provider's history preference in the same way as the real page list.
    if a.feat("hist") {
        ck("启用后可打开剪贴板", a.pages().contains(&A::Clips));
        a.isle.clips = (0..20).map(|i| Clip::new(format!("第 {i} 条"))).collect();
        open(a, A::Clips);
        a.isle_do(Do::Leaf(true)); a.isle_do(Do::Leaf(true)); a.isle_do(Do::Leaf(true));
        paint(a);
        ck("第 20 条看得到", smart::leaf(a.isle.clips.len(), CLIP_PAGE, a.isle.leaf).0.contains(&19));
        a.isle_do(Do::ClipPin(19));
        ck("固定后在最前", a.isle.clips[0].text == "第 19 条" && a.isle.clips[0].pin);
        a.isle_do(Do::ClipPin(0));
        ck("取消固定", !a.isle.clips.iter().any(|c| c.pin) && a.isle.clips.len() == 20);
    } else {
        open(a, A::Clips);
        ck("关闭历史时不提供剪贴板页", !a.pages().contains(&A::Clips) && a.stage().0 != A::Clips);
    }
    // 任务：第 6 个翻得到
    a.isle.jobs = (1..=6).map(|i| Job { win: i, name: format!("任务 {i}"), pct: 0.5, state: 2 }).collect();
    open(a, A::Job(0));
    a.isle_do(Do::Leaf(true));
    paint(a);
    ck("第 6 个任务", smart::leaf(a.isle.jobs.len(), JOB_PAGE, a.isle.leaf).0.contains(&5));
    // 固定的主活动不被新任务挤掉
    a.isle.shelf = vec!["C:\\a".into()];
    a.isle_do(Do::Lead(A::Shelf));
    a.island.as_mut().unwrap().open = false;
    ck("固定主活动", a.stage().0 == A::Shelf);
    // 收起时直接点击第一个任务圆点，应展开对应页面。
    let multi = std::mem::replace(&mut a.cfg.isle_multi, false);
    paint(a);
    let dot = a.island.as_ref().unwrap().hits.iter().find(|h| h.1 == Do::Page(A::Job(0))).map(|h| h.0);
    if let Some(q) = dot {
        let (x, y) = (((q.x + q.w / 2.0) * a.scale) as i32, ((q.y + q.h / 2.0) * a.scale) as i32);
        a.island_down(1, x, y);
        a.island_up(1, x, y);
        ck("右键圆点打开菜单", matches!(a.pop, Some(popup::Popup { kind: popup::Kind::Menu(_), .. })));
        a.island_down(0, x, y);
        a.island_up(0, x, y);
        ck("左键点回圆点收起菜单", a.pop.is_none());
    }
    ck("单击圆点展开对应页面", snap(a).0 && a.stage().0 == A::Job(0) && a.isle.leaf == 0);
    a.cfg.isle_multi = multi;
    a.island.as_mut().unwrap().open = false;
    a.isle.page = None;
    a.isle.shelf.clear();
    ck("它不在时照常排", a.stage().0 == A::Job(0));
    a.isle.lead = None;
    // 窗口已经没了的任务不说结束
    a.isle.jobs = vec![Job { win: 1, name: "关掉的".into(), pct: 0.95, state: 2 }];
    open(a, A::Tools);
    a.isle_progress();
    ck("关掉的窗口不提示", a.isle.jobs.is_empty() && a.isle.past.is_empty() && !snap(a).2);
    // 拖文件：指着落点只高亮，离开后回到原来那页
    open(a, A::Notes);
    crate::drop::FILES.store(3, std::sync::atomic::Ordering::Relaxed);
    a.isle_over(5, 5);
    ck("拖入展开落点", a.stage().0 == A::Drop);
    paint(a);
    a.isle_over_out(); a.island_settle();
    ck("移出恢复", a.stage().0 == A::Notes && a.isle.shelf.is_empty() && snap(a).0);
    crate::drop::FILES.store(0, std::sync::atomic::Ordering::Relaxed);
    a.isle_over(5, 5);
    ck("拖文字不展开", a.stage().0 == A::Notes);
    a.isle = Isle::default();
    open(a, A::Tools);
    a.isle.keep = false;
    bad
}
