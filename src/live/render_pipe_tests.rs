use super::*;
use std::time::Duration;

#[test]
fn render_config_is_minimal_and_scoped() {
    let layout = serde_json::to_string(&crate::layer::test_layout()).unwrap();
    let ch = Channel::new(
        "x",
        &layout,
        r#""dir":"fixture","level":8,"perms":["files","run","layer"],"sets":{"password":"omit"}"#,
    )
    .unwrap();
    let s = ch.feed.next().unwrap();
    assert!(!s.contains("password") && !s.contains("omit"));
    let init: Init = serde_json::from_str(&s).unwrap();
    assert!(init.layers && !init.files && init.wide);
    ch.feed.shut(true);
    assert!(!ch.wait_for_draw());
}

#[test]
#[ignore = "set DESKGLAZE_TEST_HOST; run the renderer tests serially"]
fn blocked_reply_is_private() {
    let exe = std::env::var_os("DESKGLAZE_TEST_HOST").unwrap();
    let init = serde_json::json!({"id":"fixture","dir":std::env::temp_dir(),"layers":false,
        "files":false,"wide":true,"layout":crate::layer::test_layout()})
    .to_string();
    let send = |w: &mut File, n| {
        let cmd = crate::raster::Request {
            ticket: n,
            size: [512., 512.],
            scale: 1.,
            zoom: 1.,
            ink: 0,
            ops: crate::canvas::parse("rect 0 0 512 512 0 #ff0000"),
        };
        writeln!(
            w,
            "{{\"t\":\"paint\",\"data\":{}}}",
            serde_json::to_string(&cmd).unwrap()
        )
        .unwrap();
    };
    let (_sa, pid, mut wa, ra) = connect(&exe).unwrap();
    let (_sb, pid2, mut wb, rb) = connect(&exe).unwrap();
    assert_eq!(pid, pid2);
    writeln!(wa, "{init}").unwrap();
    writeln!(wb, "{init}").unwrap();
    let mut a = BufReader::new(ra);
    let mut b = BufReader::new(rb);
    let read = |r: &mut BufReader<File>| {
        let mut header = String::new();
        r.read_line(&mut header).unwrap();
        header
    };
    send(&mut wa, 1);
    let ta = read(&mut a);
    assert!(ta.starts_with("STA "));
    assert_eq!(read(&mut a), "DGPIX 1 512 512\n");
    // A's pipe is only 64 KiB. Leave its 1 MiB payload undrained until B has completed.
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut tb = String::new();
        for ticket in 2..=5 {
            send(&mut wb, ticket);
            if ticket == 2 {
                tb = read(&mut b);
            }
            let header = read(&mut b);
            let f = read_frame(header.strip_prefix("DGPIX ").unwrap().as_bytes(), &mut b).unwrap();
            assert_eq!(ticket, f.ticket);
            assert_eq!(&f.pixels[4..8], &[0, 0, 255, 255]);
        }
        tx.send(tb).unwrap();
    });
    let tb = rx
        .recv_timeout(Duration::from_secs(8))
        .expect("B stalled behind A");
    assert!(tb.starts_with("STA ") && ta != tb);
    let f = read_frame(b"1 512 512", &mut a).unwrap();
    assert_eq!(&f.pixels[4..8], &[0, 0, 255, 255]);
}

#[test]
#[ignore = "set DESKGLAZE_TEST_HOST; run the renderer tests serially"]
fn renderer_failure_falls_back_without_restarting_script_only_peer() {
    let mut l = Link::default();
    l.layout(crate::layer::test_layout());
    let root = std::env::temp_dir().join(format!("dg-render-fault-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("test.js"),
        "let n=0; desk.on('act',()=>desk.sub(String(++n))); desk.sub('ready');",
    )
    .unwrap();
    let dir = quote(&root.to_string_lossy());
    let rest = format!(
        r#""dir":{dir},"file":"test.js","data":{dir},"perms":[],"sets":{{}},"level":11,"lang":"en","api":11"#
    );
    for id in ["a", "b"] {
        l.launch(false, 0, id, &rest, &[]).unwrap();
    }
    let wait = |l: &mut Link, id: &str, check: fn(&What) -> bool| {
        let timeout = Instant::now() + Duration::from_secs(10);
        while Instant::now() < timeout {
            for m in l.take() {
                if m.id == id && check(&m.what) {
                    return;
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("no response from {id}");
    };
    let ping = |l: &mut Link| {
        l.event("b", "act", "{}");
        wait(
            l,
            "b",
            |m| matches!(m,What::Out(o) if o.sub.as_deref().is_some_and(|s|s.parse::<u32>().is_ok())),
        );
    };
    ping(&mut l);
    let peer = |l: &Link| {
        l.workers["b"]
            .tx
            .as_ref()
            .unwrap()
            .child
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .id()
    };
    let pid = peer(&l);
    let paint = |l: &mut Link| {
        let cmd = crate::raster::Request {
            ticket: 1,
            size: [16., 16.],
            scale: 1.,
            zoom: 1.,
            ink: 0,
            ops: crate::canvas::parse("rect 0 0 16 16 0 #ff0000"),
        };
        let msg = format!(
            "{{\"t\":\"paint\",\"id\":\"a\",\"data\":{}}}",
            serde_json::to_string(&cmd).unwrap()
        );
        assert_eq!(
            l.workers["a"].tx.as_ref().unwrap().paint_queue().send(&msg),
            Fed::New
        );
        wait(l, "a", |m| matches!(m,What::Pixels(f) if f.ticket==1));
    };
    paint(&mut l);
    assert_eq!(
        l.workers["b"]
            .tx
            .as_ref()
            .unwrap()
            .render
            .as_ref()
            .unwrap()
            .pid
            .load(Ordering::Acquire),
        0
    );
    // Only terminate the renderer launched by this test's private child pool.
    SERVER
        .lock()
        .unwrap()
        .upgrade()
        .unwrap()
        .0
        .lock()
        .unwrap()
        .kill()
        .unwrap();
    wait(&mut l, "a", |m| matches!(m, What::Dead));
    assert!(l.workers["a"].private_render);
    l.launch(false, 0, "a", &rest, &[]).unwrap();
    paint(&mut l);
    ping(&mut l);
    assert_eq!(peer(&l), pid);
    l.keep(&[]);
    std::fs::remove_file(root.join("test.js")).unwrap();
    let _ = std::fs::remove_dir(root);
}
