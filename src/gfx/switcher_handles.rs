//! Run each case in a fresh test process. No desktop activation or keyboard hook.
use super::*;
use std::collections::BTreeMap;
use windows::Win32::System::{Diagnostics::ProcessSnapshotting::*, ProcessStatus::*, Threading::*};

fn histogram() -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    unsafe {
        let mut snap = HPSS::default();
        let flags =
            PSS_CAPTURE_HANDLES | PSS_CAPTURE_HANDLE_BASIC_INFORMATION | PSS_CAPTURE_HANDLE_TYPE_SPECIFIC_INFORMATION;
        let process = GetCurrentProcess();
        assert_eq!(PssCaptureSnapshot(process, flags, None, &mut snap), 0);
        let mut marker = HPSSWALK::default();
        let mut err = PssWalkMarkerCreate(None, &mut marker);
        if err == 0 {
            let mut buf = [0u8; size_of::<PSS_HANDLE_ENTRY>()];
            loop {
                err = PssWalkSnapshot(snap, PSS_WALK_HANDLES, marker, Some(&mut buf));
                if err != 0 {
                    break;
                }
                let e = buf.as_ptr().cast::<PSS_HANDLE_ENTRY>().read_unaligned();
                // The type name belongs to the walk marker. Copy only the bounded name,
                // never the name of the individual object or a handle value.
                let ty = if e.ObjectType == PSS_OBJECT_TYPE_EVENT
                    && e.Flags.contains(PSS_HANDLE_HAVE_TYPE_SPECIFIC_INFORMATION)
                {
                    if e.TypeSpecificInformation.Event.ManualReset.as_bool() {
                        "EventManual".to_owned()
                    } else {
                        "EventAuto".to_owned()
                    }
                } else if !e.TypeName.is_null() && e.TypeNameLength > 0 {
                    let s = std::slice::from_raw_parts(e.TypeName.0, e.TypeNameLength as usize / 2);
                    String::from_utf16_lossy(s).trim_end_matches('\0').to_owned()
                } else {
                    match e.ObjectType {
                        PSS_OBJECT_TYPE_EVENT => "Event",
                        PSS_OBJECT_TYPE_SECTION => "Section",
                        PSS_OBJECT_TYPE_MUTANT => "Mutant",
                        PSS_OBJECT_TYPE_SEMAPHORE => "Semaphore",
                        PSS_OBJECT_TYPE_PROCESS => "Process",
                        PSS_OBJECT_TYPE_THREAD => "Thread",
                        _ => "Other",
                    }
                    .to_owned()
                };
                *counts.entry(ty).or_default() += 1;
            }
            PssWalkMarkerFree(marker);
        }
        assert_eq!(PssFreeSnapshot(process, snap), 0);
        assert_eq!(err, ERROR_NO_MORE_ITEMS.0);
    }
    counts
}

/// Optional diagnostics on our test process only. No memory contents or addresses are logged.
pub(crate) fn memory(stage: &str) {
    if std::env::var_os("DG_SWITCHER_MEMORY").is_none() {
        return;
    }
    use windows::Win32::System::Memory::*;
    unsafe {
        let mut m = PROCESS_MEMORY_COUNTERS_EX::default();
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut m as *mut _ as _,
            size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        )
        .unwrap();
        // Resolve HeapSummary only on systems where it exists. Inspect the stable default heap only.
        let mut heap = HEAP_SUMMARY {
            cb: size_of::<HEAP_SUMMARY>() as u32,
            ..Default::default()
        };
        let kernel = GetModuleHandleW(w!("kernel32.dll")).unwrap();
        if let Some(proc) = windows::Win32::System::LibraryLoader::GetProcAddress(kernel, windows::core::s!("HeapSummary")) {
            let summary: unsafe extern "system" fn(HANDLE, u32, *mut HEAP_SUMMARY) -> windows_core::BOOL =
                std::mem::transmute(proc);
            let _ = summary(GetProcessHeap().unwrap(), 0, &mut heap);
        }
        let (mut private, mut mapped, mut image, mut regions) = (0, 0, 0, 0);
        let mut large = Vec::with_capacity(64);
        let mut cur = 0usize;
        let mut info = MEMORY_BASIC_INFORMATION::default();
        while VirtualQuery(Some(cur as _), &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) != 0 {
            if info.State == MEM_COMMIT {
                let kb = info.RegionSize / 1024;
                match info.Type {
                    MEM_PRIVATE => {
                        private += kb;
                        regions += 1;
                        if kb >= 512 {
                            large.push(kb);
                        }
                    }
                    MEM_IMAGE => image += kb,
                    MEM_MAPPED => mapped += kb,
                    _ => {}
                }
            }
            let next = (info.BaseAddress as usize).saturating_add(info.RegionSize);
            if next <= cur {
                break;
            }
            cur = next;
        }
        large.sort_unstable();
        println!("MEM {stage} private={} vm_private={private} mapped={mapped} image={image} regions={regions} heap_used={} heap_commit={} large={large:?}",
            m.PrivateUsage/1024,heap.cbAllocated/1024,heap.cbCommitted/1024);
    }
}

// Opt-in controls for comparing one resource path at a time in isolated test processes.
pub(crate) static SHARED_TEXT: std::sync::LazyLock<bool> =
    std::sync::LazyLock::new(|| std::env::var_os("DG_SWITCHER_SHARED_TEXT").is_some());
pub(crate) static OLD_UPLOAD: std::sync::LazyLock<bool> =
    std::sync::LazyLock::new(|| std::env::var_os("DG_SWITCHER_OLD_UPLOAD").is_some());

pub(crate) fn shared_lines(g: &Gfx) -> usize { g.lines.borrow().len() }

pub(crate) fn snapshot(stage: &str, g: Option<&Gfx>) {
    std::thread::sleep(std::time::Duration::from_millis(150));
    memory(stage);
    let gpu = g.and_then(Gfx::test_gpu_bytes).map(|(l, n)| (l + n) / 1024);
    unsafe {
        let mut m = PROCESS_MEMORY_COUNTERS_EX::default();
        let mut handles = 0;
        let p = GetCurrentProcess();
        GetProcessMemoryInfo(p, &mut m as *mut _ as _, size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32).unwrap();
        GetProcessHandleCount(p, &mut handles).unwrap();
        let types = if std::env::var_os("DG_NO_PSS").is_some() {
            BTreeMap::new()
        } else {
            histogram()
        };
        println!(
            "S {stage} h={handles} private={} gpu={gpu:?} gdi={} user={} types={types:?}",
            m.PrivateUsage / 1024,
            GetGuiResources(p, GR_GDIOBJECTS),
            GetGuiResources(p, GR_USEROBJECTS)
        );
    }
}

#[test]
#[ignore = "requires a Windows desktop and hardware GPU"]
fn gpu_handles() {
    let case = std::env::var("DG_PROBE").unwrap_or("dirty".into());
    println!("probe={case}");
    snapshot("start", None);
    let mut g = Gfx::new(RENDER_GPU).unwrap();
    assert_eq!(g.kind, RENDER_GPU);
    let u = g.gpu.as_ref().unwrap();
    unsafe {
        drop(u.pad(2560, 64).unwrap());
    }
    let sample = |name| snapshot(name, Some(&g));
    sample("bar");
    let (w, h) = (1600, 1100);
    let mut s = Surface::swift(&g, w!("STATIC"), true, 1.25).unwrap();
    assert!(s.direct());
    s.place(0, 0, w, h);
    sample("composition");
    let full = R::new(0., 0., 1280., 880.);
    let paint = |patch| {
        assert!(s.draw_then_ex(
            &g,
            255,
            patch,
            DrawMode::Hidden,
            |g| g.fill(full, 0., rgba(0xff0000, 1.)),
            |_, _, _| {}
        ));
    };
    paint(None);
    sample("first");
    match case.as_str() {
        "dirty" => paint(Some(R::new(40., 80., 20., 40.))),
        "full" => paint(None),
        "round" | "text" | "blend" | "subrect" => {
            assert!(s.draw_hidden(&g, 255, |g| {
                match case.as_str() {
                    "text" => g.text("App", full, 16., false, Al::L, rgba(0xffffff, 1.)),
                    "blend" => g.fill(full, 0., rgba(0xaa00bb, 0.5)),
                    "subrect" => g.fill(full.inset(20.), 0., rgba(0xaa00bb, 1.)),
                    _ => g.fill(full.inset(20.), 18., rgba(0xaa00bb, 0.85)),
                }
            }));
        }
        "batch" | "split" | "nocopy" | "noclear" | "nofill" | "region-draw" | "full-draw" => unsafe {
            let mut holder = s.swap.borrow_mut();
            let swap = holder.as_mut().unwrap();
            if case == "region-draw" {
                let (prev, back) = swap.test_buffers().unwrap();
                u.ctx.CopySubresourceRegion(&back, 0, 0, 0, 0, &prev, 0, None);
            }
            swap.bind(&u.dev, &u.dc, w, h, !matches!(case.as_str(), "nocopy" | "region-draw"))
                .unwrap();
            if case == "split" {
                u.ctx.Flush();
            }
            sample("bound");
            g.rt.BeginDraw();
            g.clip(Some(if case == "full-draw" {
                full
            } else {
                R::new(40., 80., 20., 40.)
            }));
            if case != "noclear" {
                g.rt.Clear(Some(&rgba(0, 0.)));
            }
            if case != "nofill" {
                g.fill(full, 0., rgba(0xff0000, 1.));
            }
            g.clip(None);
            g.rt.EndDraw(None, None).unwrap();
            sample("drawn");
            u.dc.SetTarget(None);
            u.ctx.Flush();
            sample("flushed");
            swap.present().unwrap();
        },
        "offscreen" => unsafe {
            // Test whether the same work outside the swap chain changes the result.
            let tex = u.tex(Gpu::desc((w as u32, h as u32))).unwrap();
            let bmp = target_bitmap(&u.dc, &tex).unwrap();
            u.dc.SetTarget(&bmp);
            g.rt.BeginDraw();
            g.rt.Clear(Some(&rgba(0, 0.)));
            g.fill(full.inset(20.), 18., rgba(0xaa00bb, 0.85));
            g.rt.EndDraw(None, None).unwrap();
            u.dc.SetTarget(None);
            u.ctx.Flush();
            sample("offscreen");
            let holder = s.swap.borrow();
            let swap = holder.as_ref().unwrap();
            let (_, back) = swap.test_buffers().unwrap();
            u.ctx.CopyResource(&back, &tex);
            u.ctx.Flush();
            sample("flushed");
            swap.present().unwrap();
        },
        "copy" | "region" | "half" | "get" => unsafe {
            let holder = s.swap.borrow();
            let swap = holder.as_ref().unwrap();
            let (prev, back) = swap.test_buffers().unwrap();
            sample("buffers");
            match case.as_str() {
                "copy" => u.ctx.CopyResource(&back, &prev),
                "region" => u.ctx.CopySubresourceRegion(&back, 0, 0, 0, 0, &prev, 0, None),
                "half" => {
                    let r = D3D11_BOX {
                        right: w as u32,
                        bottom: h as u32 / 2,
                        back: 1,
                        ..Default::default()
                    };
                    u.ctx.CopySubresourceRegion(&back, 0, 0, 0, 0, &prev, 0, Some(&r));
                }
                _ => {}
            }
            sample("recorded");
            u.ctx.Flush();
            sample("flushed");
            swap.present().unwrap();
        },
        _ => panic!("unknown probe {case}"),
    }
    sample("second");
    for _ in 0..20 {
        paint(None);
    }
    sample("repeat");
    drop(s);
    sample("closed");
    g.relax();
    sample("trim");
    unsafe {
        u.ctx.ClearState();
    }
    g.relax();
    sample("clear-state");
    g.revive(RENDER_GPU).unwrap();
    assert_eq!(g.kind, RENDER_GPU);
    snapshot("revive", Some(&g));
    drop(g);
    snapshot("device-dropped", None);
}
