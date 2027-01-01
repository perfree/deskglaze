//! Test driver only. All windows use the negative-coordinate test display.
use super::*;
use std::collections::BTreeSet;
use std::sync::atomic::Ordering;
use std::thread::sleep;
use windows::Win32::System::{ProcessStatus::*, Threading::*};

fn fixture(private: bool) -> (Link, std::path::PathBuf) {
    let root = std::env::temp_dir().join(format!("dg-render-bench-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("tile.js"),
        r#"
        const put = i => desk.layer("tile",{x:10+i%80,y:12,w:72,h:72,hit:false,
            draw:["circle 36 36 "+(15+i%18)+" #307adc","text 0 0 72 72 12 c fg "+i]});
        desk.on("act", e=>put(e.i));
        desk.on("layer", e=>desk.sub(e.type+":"+e.name+":"+e.x));
        put(0);
    "#,
    )
    .unwrap();
    std::fs::write(
        root.join("bars.js"),
        r#"
        function put(i) {
            const draw=[];
            for(let k=0;k<32;k++) {
                const h=4+(i+k*5)%80;
                draw.push("rect "+(k*18)+" "+(86-h)+" 14 "+h+" 3 #31a689");
            }
            desk.layer("bars",{x:8+i%50,y:210,w:620,h:118,hit:false,draw});
        }
        desk.on("act",e=>put(e.i));
        put(0);
    "#,
    )
    .unwrap();
    std::fs::write(root.join("panel.js"), "desk.sub('ok');").unwrap();
    let mut l = Link::default();
    l.layout(crate::layer::test_layout());
    let dir = quote(&root.to_string_lossy());
    for id in ["tile", "bars", "panel"] {
        l.workers.entry(id.into()).or_default().private_render = private;
        let perms = if id == "panel" { "[]" } else { r#"["layer"]"# };
        let rest = format!(
            r#""dir":{dir},"file":"{id}.js","data":{dir},"perms":{perms},"sets":{{}},"level":11,"lang":"en","api":11"#
        );
        l.launch(id != "panel", 0, id, &rest, &[]).unwrap();
    }
    (l, root)
}

fn request(l: &Link, ticket: u64) {
    let body = serde_json::to_string(&crate::raster::Request {
        ticket,
        size: [240., 64.],
        scale: 1.,
        zoom: 1.,
        ink: 0,
        ops: crate::canvas::parse(&format!(
            "rect 0 0 240 64 0 #ff0000; text 40 0 160 64 15 c fg {ticket}"
        )),
    })
    .unwrap();
    assert_eq!(
        l.workers["panel"]
            .tx
            .as_ref()
            .unwrap()
            .paint_queue()
            .send(&format!(r#"{{"t":"paint","id":"panel","data":{body}}}"#)),
        Fed::New
    );
}

#[derive(Default)]
struct Counts {
    tile: usize,
    bars: usize,
    frames: BTreeSet<u64>,
}
impl Counts {
    fn pump(&mut self, l: &mut Link) {
        for m in l.take() {
            match m.what {
                What::Pixels(f) => {
                    assert_eq!(m.id, "panel");
                    assert_eq!((f.w, f.h), (240, 64));
                    assert_eq!(&f.pixels[964..968], &[0, 0, 255, 255]);
                    assert!(self.frames.insert(f.ticket));
                }
                What::Desktop(crate::layer::Notice::Windows(v)) if !v.is_empty() => {
                    assert!(
                        l.owns(&m.id, v[0].hwnd),
                        "wrong window owner for {}: {:?}",
                        m.id,
                        v[0]
                    );
                    // The first snapshot can precede positioning of the hidden surface.
                    if !v[0].shown {
                        continue;
                    }
                    assert!(
                        v[0].x < -20000,
                        "unexpected location for {}: {:?}",
                        m.id,
                        v[0]
                    );
                    if m.id == "bars" {
                        self.bars += 1;
                    } else {
                        self.tile += 1;
                    }
                }
                What::Dead | What::Err(_) | What::Layer(_) => panic!("worker failure: {m:?}"),
                _ => {}
            }
        }
    }
}

fn pids(l: &Link, private: bool) -> BTreeSet<u32> {
    let mut scripts = BTreeSet::new();
    let mut draw = BTreeSet::new();
    for w in l.workers.values() {
        let tx = w.tx.as_ref().unwrap();
        scripts.insert(tx.child.lock().unwrap().as_ref().unwrap().id());
        if let Some(r) = &tx.render {
            draw.insert(r.pid.load(Ordering::Acquire));
        }
    }
    assert_eq!(scripts.len(), 3);
    assert_eq!(draw.len(), usize::from(!private));
    assert!(!draw.contains(&0) && scripts.is_disjoint(&draw));
    scripts.extend(draw);
    scripts
}

// Return private resident memory, committed private bytes and CPU time (100 ns).
fn sample(ids: &BTreeSet<u32>) -> (usize, usize, u64) {
    let mut sum = (0, 0, 0);
    for &id in ids {
        unsafe {
            let p = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, false, id).unwrap();
            let mut m = PROCESS_MEMORY_COUNTERS_EX2::default();
            GetProcessMemoryInfo(p, &mut m as *mut _ as _, size_of_val(&m) as u32).unwrap();
            let [mut a, mut b, mut k, mut u] = [FILETIME::default(); 4];
            GetProcessTimes(p, &mut a, &mut b, &mut k, &mut u).unwrap();
            CloseHandle(p).unwrap();
            let ticks = |t: FILETIME| (t.dwHighDateTime as u64) << 32 | t.dwLowDateTime as u64;
            sum.0 += m.PrivateWorkingSetSize;
            sum.1 += m.PrivateUsage;
            sum.2 += ticks(k) + ticks(u);
        }
    }
    sum
}

fn first_frames(l: &mut Link) {
    let mut seen = Counts::default();
    request(l, 0);
    let until = Instant::now() + Duration::from_secs(12);
    while seen.tile == 0 || seen.bars == 0 || seen.frames.is_empty() {
        seen.pump(l);
        assert!(
            Instant::now() < until,
            "startup timeout, tile={} bars={} panel={}",
            seen.tile,
            seen.bars,
            seen.frames.len()
        );
        sleep(Duration::from_millis(5));
    }
}

fn cleanup(mut l: Link, root: std::path::PathBuf) {
    l.keep(&[]);
    for f in ["tile.js", "bars.js", "panel.js"] {
        std::fs::remove_file(root.join(f)).unwrap();
    }
    let _ = std::fs::remove_dir(root);
}

#[test]
#[ignore = "set DESKGLAZE_TEST_HOST and run serially on a Windows desktop"]
fn concurrent_first_frames_and_input() {
    let (mut l, root) = fixture(false);
    first_frames(&mut l);
    let ids = pids(&l, false);
    l.event("tile", "@place", r#"["tile",[34,71]]"#);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        for m in l.take() {
            match m.what {
                What::Out(ref o) if o.sub.as_deref() == Some("place:tile:34") => {
                    assert_eq!(m.id, "tile");
                    assert_eq!(ids, pids(&l, false));
                    cleanup(l, root);
                    return;
                }
                What::Dead | What::Err(_) => panic!("worker failure: {m:?}"),
                _ => {}
            }
        }
        assert!(Instant::now() < deadline, "layer input was not delivered");
        sleep(Duration::from_millis(5));
    }
}

#[test]
#[ignore = "set DESKGLAZE_TEST_HOST to the release executable, DESKGLAZE_TEST_PRIVATE=1 for the pre-change binary"]
fn plugin_render_profile() {
    let private = std::env::var("DESKGLAZE_TEST_PRIVATE").as_deref() == Ok("1");
    let (mut l, root) = fixture(private);
    first_frames(&mut l);
    let ids = pids(&l, private);
    let parent = BTreeSet::from([std::process::id()]);
    println!("PROFILE private={private} workers={ids:?}");
    for (name, seconds, active) in [
        ("warmup", 3, true),
        ("active", 12, true),
        ("idle", 12, false),
    ] {
        let mut counts = Counts::default();
        let mut memory = Vec::new();
        let mut commit = Vec::new();
        let mut parent_mem = Vec::new();
        let cpu0 = sample(&ids).2;
        let driver0 = sample(&parent).2;
        let start = Instant::now();
        for i in 1..=seconds * 30 {
            if active {
                let data = format!(r#"{{"i":{i}}}"#);
                l.event("bars", "act", &data);
                if i % 3 == 0 {
                    l.event("tile", "act", &data);
                }
                if i % 2 == 0 {
                    request(&l, i);
                }
            }
            if i % 6 == 0 {
                let (ws, priv_bytes, _) = sample(&ids);
                memory.push(ws);
                commit.push(priv_bytes);
                parent_mem.push(sample(&parent).0);
            }
            let at = start + Duration::from_secs_f64(i as f64 / 30.);
            while Instant::now() < at {
                counts.pump(&mut l);
                sleep((at - Instant::now().min(at)).min(Duration::from_millis(8)));
            }
            counts.pump(&mut l);
        }
        // A request sent on the final tick can still be in flight during a busy frame.
        // Include any wait in the phase time, and reject missing / duplicate replies.
        while active
            && counts.frames.len() < (seconds * 15) as usize
            && start.elapsed() < Duration::from_secs(seconds + 1)
        {
            sleep(Duration::from_millis(2));
            counts.pump(&mut l);
        }
        let elapsed = start.elapsed().as_secs_f64();
        let cores = std::thread::available_parallelism().unwrap().get();
        let pct = |v: u64| v as f64 / (elapsed * 100000. * cores as f64);
        let cpu = pct(sample(&ids).2 - cpu0);
        let driver = pct(sample(&parent).2 - driver0);
        let median = |v: &mut Vec<usize>| {
            v.sort_unstable();
            v[v.len() / 2] as f64 / 1048576.
        };
        println!("BENCH {name} private={private} seconds={elapsed:.3} cores={cores} ws={:.2} commit={:.2} parent_ws={:.2} cpu={cpu:.4} parent_cpu={driver:.4} total_cpu={:.4} tile={} bars={} frames={}",
            median(&mut memory),median(&mut commit),median(&mut parent_mem),cpu+driver,counts.tile,counts.bars,counts.frames.len());
        if active {
            assert_eq!(counts.frames.len(), (seconds * 15) as usize);
            assert!(counts.bars >= seconds as usize * 27 && counts.tile >= seconds as usize * 9);
        }
        assert_eq!(ids, pids(&l, private));
    }
    cleanup(l, root);
}
